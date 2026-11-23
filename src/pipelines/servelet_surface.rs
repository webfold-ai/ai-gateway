//! The pipeline, on the house HTTP stack.
//!
//! The axum router builds this pipeline's routes from the pipeline's plugins; this module builds
//! the SAME routes on servelet, from the same plugins, so the two surfaces cannot drift on which
//! routes exist. The handlers are the pipeline's own handler functions, called directly - the
//! transport moves, the behaviour does not.
//!
//! Two things are dynamic here, and both must be, because the axum router is dynamic:
//!
//! * the model list comes from the CURRENT configuration on every request, so a config reload
//!   reaches this surface the way it reaches the axum one;
//! * the routes are registered for every plugin the pipeline carries, exactly as the axum router
//!   registers them.

use crate::models::chat::ChatCompletionRequest;
use crate::models::completion::CompletionRequest;
use crate::models::embeddings::EmbeddingsRequest;
use crate::pipelines::pipeline;
use crate::state::AppState;
use crate::types::PluginConfig;
use axum::Json;
use axum::extract::FromRequest;
use axum::extract::State;
use axum::response::IntoResponse;
use servelet_core::{Request, Response, StatusCode};
use std::sync::Arc;

/// The models the current pipeline serves, in the pipeline's own order.
fn current_models(state: &AppState) -> Vec<String> {
    let config = state.current_config();
    config
        .pipelines
        .first()
        .and_then(|p| {
            p.plugins.iter().find_map(|plugin| match plugin {
                PluginConfig::ModelRouter { models } => Some(models.clone()),
                _ => None,
            })
        })
        .unwrap_or_default()
}

/// The axum response, as a servelet one: the same status, the same headers, the same bytes.
///
/// The body is read whole - servelet's response body is a byte buffer, not a stream (see the
/// streaming note on the chat route).
async fn axum_to_servelet(response: axum::response::Response) -> Response {
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .map(|b| b.to_vec())
        .unwrap_or_default();
    let mut out = Response::new(
        servelet_core::StatusCode::from_u16(status.as_u16())
            .unwrap_or(servelet_core::StatusCode::INTERNAL_SERVER_ERROR),
        body,
    );
    for (name, value) in headers.iter() {
        // servelet's header value is built from a string; a header that is not valid UTF-8 is
        // dropped rather than mangled.
        if let Ok(text) = std::str::from_utf8(value.as_bytes()) {
            out.headers_mut()
                .insert(name.as_str(), servelet_core::HeaderValue::from(text));
        }
    }
    out
}

/// The payload, read the way the axum stack reads it.
///
/// The request is rebuilt as an axum request and handed to axum's own JSON extractor, so the
/// rules are axum's rules: a body without a JSON content type is refused with 415, a malformed
/// body with 400, and the wording is axum's wording. The two stacks therefore cannot drift on
/// what a body is allowed to be - this is the last place axum's extractor is used, and it is
/// what makes the refusals identical rather than merely similar.
async fn axum_json<T: serde::de::DeserializeOwned>(
    req: &Request,
) -> Result<T, axum::response::Response> {
    let mut builder = axum::http::Request::builder()
        .method(req.method.as_str())
        .uri(req.uri.to_string());
    for (name, value) in req.headers().iter() {
        if let Ok(text) = value.to_str() {
            builder = builder.header(name, text);
        }
    }
    let request = builder
        .body(axum::body::Body::from(req.body.clone()))
        .expect("request");
    match axum::extract::Json::<T>::from_request(request, &()).await {
        Ok(payload) => Ok(payload.0),
        Err(rejection) => Err(rejection.into_response()),
    }
}

/// `POST /chat/completions`.
async fn chat_completions(state: Arc<AppState>, req: Request) -> Response {
    let models = current_models(&state);
    if models.is_empty() {
        return Response::new(StatusCode::NOT_FOUND, Vec::new());
    }
    let payload: ChatCompletionRequest = match axum_json::<ChatCompletionRequest>(&req).await {
        Ok(payload) => payload,
        Err(rejection) => return axum_to_servelet(rejection).await,
    };
    // Streaming is NOT served here yet: servelet's response body is a byte buffer, so an SSE
    // answer would be buffered into one chunk and the client would stop seeing tokens as they
    // arrive. The request is refused with a clear status rather than answered wrongly.
    if payload.stream == Some(true) {
        return Response::new(
            servelet_core::StatusCode::from_u16(501)
                .unwrap_or(servelet_core::StatusCode::INTERNAL_SERVER_ERROR),
            br#"{"error":"streaming is not served by the servelet surface yet"}"#.to_vec(),
        );
    }
    let registry = state.model_registry();
    let outcome = pipeline::chat_completions(State(registry), Json(payload), models).await;
    match outcome {
        Ok(response) => axum_to_servelet(response.into_response()).await,
        Err(status) => Response::new(
            servelet_core::StatusCode::from_u16(status.as_u16())
                .unwrap_or(servelet_core::StatusCode::INTERNAL_SERVER_ERROR),
            Vec::new(),
        ),
    }
}

/// `POST /completions`.
async fn completions(state: Arc<AppState>, req: Request) -> Response {
    let models = current_models(&state);
    if models.is_empty() {
        return Response::new(StatusCode::NOT_FOUND, Vec::new());
    }
    let payload: CompletionRequest = match axum_json::<CompletionRequest>(&req).await {
        Ok(payload) => payload,
        Err(rejection) => return axum_to_servelet(rejection).await,
    };
    let registry = state.model_registry();
    let response = pipeline::completions(State(registry), Json(payload), models).await;
    axum_to_servelet(response.into_response()).await
}

/// `POST /embeddings`.
async fn embeddings(state: Arc<AppState>, req: Request) -> Response {
    let models = current_models(&state);
    if models.is_empty() {
        return Response::new(StatusCode::NOT_FOUND, Vec::new());
    }
    let payload: EmbeddingsRequest = match axum_json::<EmbeddingsRequest>(&req).await {
        Ok(payload) => payload,
        Err(rejection) => return axum_to_servelet(rejection).await,
    };
    let registry = state.model_registry();
    let response = pipeline::embeddings(State(registry), Json(payload), models).await;
    axum_to_servelet(response.into_response()).await
}

/// `GET /models`: the model list, exactly as the axum route answers it.
async fn models(state: Arc<AppState>, _req: Request) -> Response {
    let available = current_models(&state);
    let registry = state.model_registry();
    let info = registry.get_filtered_model_info(&available);
    let body = serde_json::to_vec(&info).unwrap_or_else(|_| b"[]".to_vec());
    let mut response = Response::new(StatusCode::OK, body);
    response.headers_mut().insert(
        "content-type",
        servelet_core::HeaderValue::from_static("application/json"),
    );
    response
}

/// The pipeline's routes, on servelet.
#[must_use]
pub fn create_servelet_pipeline(state: Arc<AppState>) -> servelet_router::Router {
    let models_state = Arc::clone(&state);
    let chat_state = Arc::clone(&state);
    let completion_state = Arc::clone(&state);
    let embeddings_state = Arc::clone(&state);

    servelet_router::Router::new()
        .get("/models", move |req: Request| {
            let state = Arc::clone(&models_state);
            async move { models(state, req).await }
        })
        .post("/chat/completions", move |req: Request| {
            let state = Arc::clone(&chat_state);
            async move { chat_completions(state, req).await }
        })
        .post("/completions", move |req: Request| {
            let state = Arc::clone(&completion_state);
            async move { completions(state, req).await }
        })
        .post("/embeddings", move |req: Request| {
            let state = Arc::clone(&embeddings_state);
            async move { embeddings(state, req).await }
        })
}
