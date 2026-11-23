use super::models::{GeminiChatRequest, GeminiChatResponse, VertexAIStreamChunk};
use super::transport_compat::{VertexAIHttp, VertexAuth};
use crate::config::models::{ModelConfig, Provider as ProviderConfig};
use crate::models::chat::{ChatCompletionRequest, ChatCompletionResponse};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::embeddings::{
    Embedding, Embeddings, EmbeddingsInput, EmbeddingsRequest, EmbeddingsResponse,
};
use crate::models::streaming::ChatCompletionChunk;
use crate::models::usage::EmbeddingUsage;
use crate::providers::provider::Provider;
use crate::types::ProviderType;
use async_trait::async_trait;
use axum::http::StatusCode;
use futures::StreamExt;
use reqwest::Client;
use reqwest_streams::JsonStreamResponse;
use reqwest_streams::error::{StreamBodyError, StreamBodyKind};
use serde_json::json;
use tracing::{debug, error};
use yup_oauth2::{ServiceAccountAuthenticator, ServiceAccountKey};

const STREAM_BUFFER_SIZE: usize = 8192;

pub struct VertexAIProvider {
    config: ProviderConfig,
    /// Feature-gated transport backend (see `super::transport_compat`).
    /// Non-streaming chat + embeddings route through this. Streaming chat
    /// uses `stream_client` because `reqwest_streams::JsonArrayStream`
    /// is reqwest-specific; that migration is the follow-up slice.
    http_client: VertexAIHttp,
    stream_client: Client,
    project_id: String,
    location: String,
}

impl VertexAIProvider {
    // API key → Gemini Developer API, Service account → Vertex AI
    fn uses_api_key(&self) -> bool {
        !self.config.api_key.is_empty()
    }

    /// Build a one-shot `VertexAIHttp` whose auth is set per request. The
    /// underlying client is reused (clone of `http_client.client()`) — only the
    /// auth strategy swaps. Used by the three endpoint branches so they
    /// don't have to instantiate a fresh `Client` each request.
    #[allow(dead_code)]
    fn with_auth(&self, auth: VertexAuth) -> VertexAIHttp {
        VertexAIHttp::new_with_client(self.http_client.client(), auth)
    }

    /// One-shot POST that picks the per-call auth strategy internally. Chat
    /// completions and embeddings both route through this so the auth
    /// plumbing lives in one place.
    async fn do_post<T: serde::Serialize>(
        &self,
        auth: VertexAuth,
        url: &str,
        body: &T,
    ) -> Result<super::transport_compat::VertexAIReply, String> {
        let http =
            super::transport_compat::VertexAIHttp::new_with_client(self.http_client.client(), auth);
        http.post(url, body).await
    }

    async fn get_oauth_token(&self) -> Result<String, StatusCode> {
        debug!("Getting OAuth token for service account...");

        // Special case for tests - return dummy token when in test mode
        if self
            .config
            .params
            .get("use_test_auth")
            .is_some_and(|v| v == "true")
        {
            debug!("Using test auth mode, returning dummy token");
            return Ok("test-token-for-vertex-ai".to_string());
        }

        let key_path = self
            .config
            .params
            .get("credentials_path")
            .map(|p| p.to_string())
            .or_else(|| std::env::var("GOOGLE_APPLICATION_CREDENTIALS").ok())
            .expect("Either api_key, credentials_path in config, or GOOGLE_APPLICATION_CREDENTIALS environment variable must be set");

        debug!("Reading service account key from: {}", key_path);
        let key_json =
            std::fs::read_to_string(key_path).expect("Failed to read service account key file");

        debug!(
            "Service account key file content length: {}",
            key_json.len()
        );
        let sa_key: ServiceAccountKey =
            serde_json::from_str(&key_json).expect("Failed to parse service account key");

        debug!("Successfully parsed service account key");
        let auth = ServiceAccountAuthenticator::builder(sa_key)
            .build()
            .await
            .expect("Failed to create authenticator");

        debug!("Created authenticator, requesting token...");
        let scopes = &["https://www.googleapis.com/auth/cloud-platform"];
        let token = auth.token(scopes).await.map_err(|e| {
            error!("Failed to get access token: {}", e);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

        debug!("Successfully obtained token");
        Ok(token.token().unwrap_or_default().to_string())
    }

    pub fn validate_location(location: &str) -> Result<String, String> {
        let sanitized = location
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-')
            .collect::<String>();

        if sanitized.is_empty() || sanitized != location {
            Err(format!(
                "Invalid location provided: '{location}'. Location must contain only alphanumeric characters and hyphens."
            ))
        } else {
            Ok(sanitized)
        }
    }
}

#[async_trait]
impl Provider for VertexAIProvider {
    fn new(config: &ProviderConfig) -> Self {
        let has_api_key = !config.api_key.is_empty();

        let project_id = config.params.get("project_id").cloned().unwrap_or_default();
        let location_str = config.params.get("location").cloned().unwrap_or_default();

        // project_id and location only required for service account mode
        if !has_api_key && (project_id.is_empty() || location_str.is_empty()) {
            panic!("project_id and location are required when no api_key is provided");
        }

        let location = if location_str.is_empty() {
            String::new()
        } else {
            Self::validate_location(&location_str)
                .expect("Invalid location provided in configuration")
        };

        Self {
            config: config.clone(),
            http_client: VertexAIHttp::new(VertexAuth::TestToken),
            stream_client: Client::new(),
            project_id,
            location,
        }
    }

    fn key(&self) -> String {
        self.config.key.clone()
    }

    fn r#type(&self) -> ProviderType {
        ProviderType::VertexAI
    }

    async fn chat_completions(
        &self,
        payload: ChatCompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<ChatCompletionResponse, StatusCode> {
        tracing::debug!(
            "🎯 VertexAI provider received request for model: {}",
            payload.model
        );

        // Validate reasoning config if present
        if let Some(reasoning) = &payload.reasoning {
            tracing::debug!("🧠 VertexAI processing reasoning config: {:?}", reasoning);

            if let Err(e) = reasoning.validate() {
                tracing::error!("❌ VertexAI reasoning validation failed: {}", e);
                return Err(StatusCode::BAD_REQUEST);
            }

            if let Some(thinking_budget) = reasoning.to_gemini_thinking_budget() {
                tracing::info!(
                    "✅ VertexAI reasoning enabled with thinking_budget: {} tokens",
                    thinking_budget
                );
            } else {
                tracing::debug!(
                    "ℹ️ VertexAI reasoning config present but no valid parameters (effort: {:?}, max_tokens: {:?})",
                    reasoning.effort,
                    reasoning.max_tokens
                );
            }
        } else {
            tracing::debug!("ℹ️ VertexAI no reasoning config provided");
        }

        let endpoint_suffix = if payload.stream.unwrap_or(false) {
            "streamGenerateContent"
        } else {
            "generateContent"
        };

        // Determine if we're in test mode
        let is_test_mode = self
            .config
            .params
            .get("use_test_auth")
            .map_or(false, |v| v == "true");

        let request_body = GeminiChatRequest::from(payload.clone());
        let has_structured_output = request_body
            .generation_config
            .as_ref()
            .map(|config| config.response_schema.is_some())
            .unwrap_or(false);

        // Build endpoint and request based on auth mode
        let response_result = if is_test_mode {
            let test_endpoint = std::env::var("VERTEXAI_TEST_ENDPOINT")
                .unwrap_or_else(|_| "http://localhost:8080".to_string());
            debug!("Using test endpoint: {}", test_endpoint);
            self.do_post(VertexAuth::TestToken, &test_endpoint, &request_body)
                .await
        } else if self.uses_api_key() {
            // API key mode → Gemini Developer API
            let endpoint = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{}:{}",
                payload.model, endpoint_suffix
            );
            tracing::debug!("🌐 Using Gemini Developer API: {}", endpoint);
            self.do_post(
                VertexAuth::ApiKey(self.config.api_key.clone()),
                &endpoint,
                &request_body,
            )
            .await
        } else {
            // Service account mode → Vertex AI
            let auth_token = self.get_oauth_token().await?;
            let service_endpoint = format!("{}-aiplatform.googleapis.com", self.location);
            let full_model_path = format!(
                "projects/{}/locations/{}/publishers/google/models/{}",
                self.project_id, self.location, payload.model
            );
            let endpoint =
                format!("https://{service_endpoint}/v1/{full_model_path}:{endpoint_suffix}");
            tracing::debug!("🌐 Using Vertex AI: {}", endpoint);
            self.do_post(
                VertexAuth::OAuth(std::sync::Arc::new(move || Ok(auth_token.clone()))),
                &endpoint,
                &request_body,
            )
            .await
        };

        let reply = match response_result {
            Ok(reply) => reply,
            Err(e) => {
                error!("VertexAI API request failed before getting response: {}", e);
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        };

        let status = reply.status;
        debug!("Response status: {}", status);

        if (200..300).contains(&status) {
            if payload.stream.unwrap_or(false) {
                // Streaming path stays on reqwest because
                // `reqwest_streams::JsonArrayStream` is reqwest-specific.
                // SSE → transport is Phase 4.2 slice 4/2.
                //
                // Re-issue the streaming POST through the dedicated
                // `stream_client` for the three auth modes.
                let stream_req = if is_test_mode {
                    let test_endpoint = std::env::var("VERTEXAI_TEST_ENDPOINT")
                        .unwrap_or_else(|_| "http://localhost:8080".to_string());
                    debug!("Streaming via test endpoint: {}", test_endpoint);
                    self.stream_client
                        .post(&test_endpoint)
                        .bearer_auth("test-token-for-vertex-ai")
                        .json(&request_body)
                        .send()
                        .await
                } else if self.uses_api_key() {
                    let endpoint = format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{}:streamGenerateContent",
                        payload.model
                    );
                    tracing::debug!("Streaming via Gemini Developer API: {}", endpoint);
                    self.stream_client
                        .post(&endpoint)
                        .header("x-goog-api-key", &self.config.api_key)
                        .json(&request_body)
                        .send()
                        .await
                } else {
                    let auth_token = self.get_oauth_token().await?;
                    let service_endpoint = format!("{}-aiplatform.googleapis.com", self.location);
                    let full_model_path = format!(
                        "projects/{}/locations/{}/publishers/google/models/{}",
                        self.project_id, self.location, payload.model
                    );
                    let endpoint = format!(
                        "https://{service_endpoint}/v1/{full_model_path}:streamGenerateContent"
                    );
                    tracing::debug!("Streaming via Vertex AI: {}", endpoint);
                    self.stream_client
                        .post(&endpoint)
                        .bearer_auth(auth_token)
                        .json(&request_body)
                        .send()
                        .await
                };
                let response = match stream_req {
                    Ok(r) => r,
                    Err(e) => {
                        error!("VertexAI stream request failed: {}", e);
                        return Err(StatusCode::INTERNAL_SERVER_ERROR);
                    }
                };
                if !response.status().is_success() {
                    let s = response.status().as_u16();
                    let body = response.text().await.unwrap_or_default();
                    error!("VertexAI stream non-success: {} body={}", s, body);
                    return Err(
                        StatusCode::from_u16(s).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
                    );
                }
                let model = payload.model.clone();
                let stream = response
                    .json_array_stream::<VertexAIStreamChunk>(STREAM_BUFFER_SIZE)
                    .map(move |result| {
                        result
                            .map(|chunk| {
                                let mut completion_chunk: ChatCompletionChunk = chunk.into();
                                completion_chunk.model = model.clone();
                                completion_chunk
                            })
                            .map_err(|e| {
                                StreamBodyError::new(
                                    StreamBodyKind::CodecError,
                                    Some(Box::new(e)),
                                    None,
                                )
                            })
                    });
                Ok(ChatCompletionResponse::Stream(Box::pin(stream)))
            } else {
                let response_text = std::str::from_utf8(&reply.body).map_err(|e| {
                    error!("Non-UTF8 VertexAI response: {}", e);
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
                debug!("Raw VertexAI Response Body: {}", response_text);

                // In test mode, we may be getting an array directly from the mock server
                // since we saved multiple interactions in a single array
                if is_test_mode && response_text.trim().starts_with('[') {
                    debug!("Test mode detected array response, extracting first item");
                    let array: Vec<serde_json::Value> = serde_json::from_str(response_text)
                        .map_err(|e| {
                            error!("Failed to parse test response as array: {}", e);
                            StatusCode::INTERNAL_SERVER_ERROR
                        })?;

                    if let Some(first_item) = array.first() {
                        let item_str = serde_json::to_string(first_item).unwrap_or_default();
                        debug!("Using first item from array: {}", item_str);

                        let gemini_response: GeminiChatResponse = serde_json::from_str(&item_str)
                            .map_err(|e| {
                            error!("Failed to parse test item as GeminiChatResponse: {}", e);
                            StatusCode::INTERNAL_SERVER_ERROR
                        })?;

                        return Ok(ChatCompletionResponse::NonStream(
                            gemini_response.to_openai_with_structured_output(
                                payload.model,
                                has_structured_output,
                            ),
                        ));
                    }
                }

                // Regular parsing for normal API responses
                let gemini_response: GeminiChatResponse = serde_json::from_str(response_text)
                    .map_err(|e| {
                        error!(
                            "Failed to parse response as GeminiChatResponse. Error: {}, Raw Response: {}",
                            e,
                            response_text
                        );
                        StatusCode::INTERNAL_SERVER_ERROR
                    })?;

                Ok(ChatCompletionResponse::NonStream(
                    gemini_response
                        .to_openai_with_structured_output(payload.model, has_structured_output),
                ))
            }
        } else {
            let error_text = String::from_utf8_lossy(&reply.body);
            error!(
                "VertexAI API request failed with status {}. Error body: {}",
                status, error_text
            );
            Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        }
    }

    async fn completions(
        &self,
        _payload: CompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<CompletionResponse, StatusCode> {
        unimplemented!(
            "Text completions are not supported for Vertex AI. Use chat_completions instead."
        )
    }

    async fn embeddings(
        &self,
        payload: EmbeddingsRequest,
        _model_config: &ModelConfig,
    ) -> Result<EmbeddingsResponse, StatusCode> {
        // Determine if we're in test mode
        let is_test_mode = self
            .config
            .params
            .get("use_test_auth")
            .map_or(false, |v| v == "true");

        // Vertex AI format: {"instances": [{"content": "..."}], "parameters": {...}}
        let vertex_request_body = json!({
            "instances": match &payload.input {
                EmbeddingsInput::Single(text) => vec![json!({"content": text})],
                EmbeddingsInput::Multiple(texts) => texts.iter()
                    .map(|text| json!({"content": text}))
                    .collect::<Vec<_>>(),
                EmbeddingsInput::SingleTokenIds(tokens) => vec![json!({"content": tokens.iter().map(|t| t.to_string()).collect::<Vec<String>>().join(" ")})],
                EmbeddingsInput::MultipleTokenIds(token_arrays) => token_arrays.iter()
                    .map(|tokens| json!({"content": tokens.iter().map(|t| t.to_string()).collect::<Vec<String>>().join(" ")}))
                    .collect::<Vec<_>>(),
            },
            "parameters": {
                "autoTruncate": true
            }
        });

        // Gemini API format: {"content": {"parts": [{"text": "..."}]}}
        let text_for_gemini = match &payload.input {
            EmbeddingsInput::Single(text) => text.clone(),
            EmbeddingsInput::Multiple(texts) => texts.first().cloned().unwrap_or_default(),
            EmbeddingsInput::SingleTokenIds(tokens) => tokens
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(" "),
            EmbeddingsInput::MultipleTokenIds(token_arrays) => token_arrays
                .first()
                .map(|tokens| {
                    tokens
                        .iter()
                        .map(|t| t.to_string())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default(),
        };
        let gemini_request_body = json!({
            "content": {
                "parts": [{"text": text_for_gemini}]
            }
        });

        let reply = if is_test_mode {
            let test_endpoint = std::env::var("VERTEXAI_TEST_ENDPOINT")
                .unwrap_or_else(|_| "http://localhost:8080".to_string());
            debug!("Using test endpoint for embeddings: {}", test_endpoint);
            self.do_post(VertexAuth::TestToken, &test_endpoint, &vertex_request_body).await
        } else if self.uses_api_key() {
            // API key mode → Gemini Developer API
            let endpoint = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{}:embedContent",
                payload.model
            );
            debug!("Using Gemini Developer API for embeddings: {}", endpoint);
            self.do_post(VertexAuth::ApiKey(self.config.api_key.clone()), &endpoint, &gemini_request_body).await
        } else {
            // Service account mode → Vertex AI
            let auth_token = self.get_oauth_token().await?;
            let endpoint = format!(
                "https://{}-aiplatform.googleapis.com/v1/projects/{}/locations/{}/publishers/google/models/{}:predict",
                self.location, self.project_id, self.location, payload.model
            );
            debug!("Using Vertex AI for embeddings: {}", endpoint);
            self.do_post(
                VertexAuth::OAuth(std::sync::Arc::new(move || Ok(auth_token.clone()))),
                &endpoint,
                &vertex_request_body,
            ).await
        }
        .map_err(|e| {
            error!("VertexAI API request error: {}", e);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

        let status = reply.status;
        debug!("Embeddings response status: {}", status);

        if (200..300).contains(&status) {
            let response_text = std::str::from_utf8(&reply.body).map_err(|e| {
                error!("Non-UTF8 VertexAI embeddings response: {}", e);
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
            debug!("Embeddings response body: {}", response_text);

            // In test mode, we may be getting an array directly from the mock server
            // since we saved multiple interactions in a single array
            if is_test_mode && response_text.trim().starts_with('[') {
                debug!("Test mode detected array response for embeddings, extracting first item");
                let array: Vec<serde_json::Value> =
                    serde_json::from_str(&response_text).map_err(|e| {
                        error!("Failed to parse test response as array: {}", e);
                        StatusCode::INTERNAL_SERVER_ERROR
                    })?;

                if let Some(first_item) = array.first() {
                    // Use the first item from the array as the response
                    return Ok(EmbeddingsResponse {
                        object: "list".to_string(),
                        data: first_item["data"]
                            .as_array()
                            .unwrap_or(&vec![])
                            .iter()
                            .enumerate()
                            .map(|(i, emb)| Embeddings {
                                object: "embedding".to_string(),
                                embedding: Embedding::Float(
                                    emb["embedding"]
                                        .as_array()
                                        .unwrap_or(&vec![])
                                        .iter()
                                        .filter_map(|v| v.as_f64().map(|f| f as f32))
                                        .collect::<Vec<f32>>(),
                                ),
                                index: i,
                            })
                            .collect(),
                        model: payload.model,
                        usage: EmbeddingUsage {
                            prompt_tokens: Some(0),
                            total_tokens: Some(0),
                        },
                    });
                }
            }

            // Normal processing for regular API responses
            let gemini_response: serde_json::Value =
                serde_json::from_str(&response_text).map_err(|e| {
                    error!("Failed to parse response as JSON: {}", e);
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;

            // Extract embeddings from updated response format
            let embeddings = gemini_response["predictions"]
                .as_array()
                .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?
                .iter()
                .enumerate()
                .map(|(i, pred)| Embeddings {
                    object: "embedding".to_string(),
                    embedding: Embedding::Float(
                        pred["embeddings"]["values"]
                            .as_array()
                            .unwrap_or(&vec![])
                            .iter()
                            .filter_map(|v| v.as_f64().map(|f| f as f32))
                            .collect::<Vec<f32>>(),
                    ),
                    index: i,
                })
                .collect();

            Ok(EmbeddingsResponse {
                object: "list".to_string(),
                data: embeddings,
                model: payload.model,
                usage: EmbeddingUsage {
                    prompt_tokens: Some(0),
                    total_tokens: Some(0),
                },
            })
        } else {
            let error_text = String::from_utf8_lossy(&reply.body);
            error!("VertexAI API request error: {}", error_text);
            Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        }
    }
}

#[cfg(test)]
impl VertexAIProvider {
    pub fn with_test_client(config: &ProviderConfig, client: reqwest::Client) -> Self {
        let project_id = config
            .params
            .get("project_id")
            .cloned()
            .unwrap_or_else(|| "".to_string());

        let location_str = config
            .params
            .get("location")
            .cloned()
            .unwrap_or_else(|| "".to_string());

        let location = Self::validate_location(&location_str)
            .expect("Invalid location provided for test client configuration");

        Self {
            config: config.clone(),
            http_client: VertexAIHttp::new(VertexAuth::TestToken),
            stream_client: client,
            project_id,
            location,
        }
    }
}
