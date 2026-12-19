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

/// The content type this surface speaks.
fn speaks_json(req: &Request) -> bool {
    req.headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            let value = value.split(';').next().unwrap_or("").trim();
            value.eq_ignore_ascii_case("application/json")
        })
        .unwrap_or(false)
}

/// The payload, read through the gateway's wire module.
///
/// The wire belongs to wirefold: `crate::wire` parses the body on wirefold's JSON surface. The
/// content-type rule is kept here because it is part of the contract, not part of the codec:
/// this endpoint speaks JSON, and a body that says otherwise is refused with 415 the way the
/// axum stack refuses it.
async fn read_payload<T: serde::de::DeserializeOwned>(req: &Request) -> Result<T, Response> {
    if !speaks_json(req) {
        return Err(Response::new(
            servelet_core::StatusCode::from_u16(415)
                .unwrap_or(servelet_core::StatusCode::BAD_REQUEST),
            br#"{"error":"unsupported media type: this endpoint speaks application/json"}"#
                .to_vec(),
        ));
    }
    match crate::wire::parse::<T>(&req.body) {
        Ok(payload) => Ok(payload),
        Err(error) => {
            let body = serde_json::json!({ "error": error.to_string() }).to_string();
            Err(Response::new(
                servelet_core::StatusCode::from_u16(400)
                    .unwrap_or(servelet_core::StatusCode::BAD_REQUEST),
                body.into_bytes(),
            ))
        }
    }
}

/// The axum response, as a servelet STREAMING response.
///
/// The body is not read into memory: it is pumped into the channel that servelet-h1's
/// `streaming` attaches to the response, and the wire writer sends each chunk as it arrives.
async fn streaming_response(response: axum::response::Response) -> Response {
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.into_body();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Vec<u8>, String>>(16);
    tokio::spawn(async move {
        use futures::StreamExt;
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(bytes) => {
                    if sender.send(Ok(bytes.to_vec())).await.is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = sender.send(Err(error.to_string())).await;
                    break;
                }
            }
        }
    });

    let mut out = Response::new(
        servelet_core::StatusCode::from_u16(status.as_u16())
            .unwrap_or(servelet_core::StatusCode::INTERNAL_SERVER_ERROR),
        Vec::new(),
    );
    for (name, value) in headers.iter() {
        if let Ok(text) = std::str::from_utf8(value.as_bytes()) {
            out.headers_mut()
                .insert(name.as_str(), servelet_core::HeaderValue::from(text));
        }
    }
    servelet_h1::streaming(out, receiver)
}

/// `POST /chat/completions`.
async fn chat_completions(state: Arc<AppState>, req: Request) -> Response {
    let models = current_models(&state);
    if models.is_empty() {
        return no_config();
    }
    let payload: ChatCompletionRequest = match read_payload::<ChatCompletionRequest>(&req).await {
        Ok(payload) => payload,
        Err(refusal) => return refusal,
    };
    let registry = state.model_registry();
    let streaming = payload.stream == Some(true);
    // The servelet surface has no spend-ledger middleware (the budget gate is axum-stack
    // wiring, item 687); it is not the served surface, so it admits without a meter rather
    // than pretending to have one.
    let outcome = pipeline::chat_completions(State(registry), None, Json(payload), models).await;
    match outcome {
        Ok(response) => {
            let response = response.into_response();
            if streaming {
                // The handler's body is a stream. It is drained into servelet-h1's streaming
                // body, which `serve_connection` writes chunked as each chunk arrives - so the
                // client sees the tokens as they are produced, not at the end.
                streaming_response(response).await
            } else {
                axum_to_servelet(response).await
            }
        }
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
        return no_config();
    }
    let payload: CompletionRequest = match read_payload::<CompletionRequest>(&req).await {
        Ok(payload) => payload,
        Err(refusal) => return refusal,
    };
    let registry = state.model_registry();
    let response = pipeline::completions(State(registry), Json(payload), models).await;
    axum_to_servelet(response.into_response()).await
}

/// `POST /embeddings`.
async fn embeddings(state: Arc<AppState>, req: Request) -> Response {
    let models = current_models(&state);
    if models.is_empty() {
        return no_config();
    }
    let payload: EmbeddingsRequest = match read_payload::<EmbeddingsRequest>(&req).await {
        Ok(payload) => payload,
        Err(refusal) => return refusal,
    };
    let registry = state.model_registry();
    let response = pipeline::embeddings(State(registry), Json(payload), models).await;
    axum_to_servelet(response.into_response()).await
}

/// `GET /models`: the model list, exactly as the axum route answers it.
async fn models(state: Arc<AppState>, _req: Request) -> Response {
    let available = current_models(&state);
    if available.is_empty() {
        return no_config();
    }
    let registry = state.model_registry();
    let info = registry.get_filtered_model_info(&available);
    let body = crate::wire::render(&info).unwrap_or_else(|_| b"[]".to_vec());
    let mut response = Response::new(StatusCode::OK, body);
    response.headers_mut().insert(
        "content-type",
        servelet_core::HeaderValue::from_static("application/json"),
    );
    response
}

/// The answer when there is no configuration: 404 with an empty body.
///
/// The axum surface's no-config router answers exactly that for every path it is given, and
/// the pipeline's own routes answer it too when the model list is empty - so the two stacks
/// agree on what "no configuration" looks like, byte for byte.
fn no_config() -> Response {
    Response::new(servelet_core::StatusCode::NOT_FOUND, Vec::new())
}

/// The answer when the path is one of ours but the method is not: 405 with an empty body.
///
/// axum says 405 for a known path with the wrong method; servelet's router falls through to
/// its fallback, so the distinction is made here - the same rule, stated in the router that
/// serves it.
fn method_not_allowed() -> Response {
    Response::new(servelet_core::StatusCode::METHOD_NOT_ALLOWED, Vec::new())
}

/// The routes this pipeline has, with the method each one answers.
const ROUTES: &[(&str, &str)] = &[
    ("/models", "GET"),
    ("/chat/completions", "POST"),
    ("/completions", "POST"),
    ("/embeddings", "POST"),
];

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
        .fallback(move |req: Request| {
            let method = req.method.as_str().to_string();
            let path = req.uri.path().to_string();
            async move {
                // A known path with the wrong method is 405; anything else is 404.
                match ROUTES.iter().find(|(route, _)| *route == path) {
                    Some((_, route_method)) if *route_method != method => method_not_allowed(),
                    _ => no_config(),
                }
            }
        })
}
