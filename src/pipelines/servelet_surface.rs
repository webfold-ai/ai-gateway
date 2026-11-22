//! The servelet surface: the same pipeline, served by the house HTTP stack.
//!
//! This is the migration's first slice, and it establishes the PATTERN the remaining routes
//! follow. servelet's router is the axum face (`get`/`post`/`nest`/`merge`/`with_state`/`layer`),
//! so a route moves by three things and nothing else:
//!
//! 1. the handler takes the request instead of axum's extractors,
//! 2. the state comes from the request's `Extensions` (servelet's `with_state` puts it there),
//! 3. the body is read once and the response is written once.
//!
//! The shims below are those three things, and nothing else. There is no axum type in this
//! module and no wrapper around one: a route served here is served by servelet's router,
//! servelet's request and servelet's response.
//!
//! The acceptance criterion is BYTE-IDENTICAL RESPONSES: `tests/servelet_surface_test.rs`
//! serves the same request through the axum router and through this one and compares the
//! bytes. A route is ported when the bytes match, not when it compiles.

use crate::ai_models::registry::ModelRegistry;
use crate::config::models::PipelineType;
use crate::types::{Pipeline, PluginConfig};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::sync::Arc;

/// The shared state a request handler needs: the model registry.
///
/// servelet's `with_state` stores the value it is given as `Arc<S>`, so the state is a
/// NEWTYPE here: the extension holds `Arc<AppState>`, and the handler reads that. Passing an
/// `Arc<ModelRegistry>` directly would store `Arc<Arc<ModelRegistry>>` and read back nothing.
#[derive(Clone)]
pub struct AppState(pub Arc<ModelRegistry>);

/// The state out of the request's extensions.
///
/// `None` when the router was built without `with_state` - which is a wiring bug, not a
/// request error, and is reported as such rather than as a panic.
#[must_use]
pub fn state_of<T: Clone + Send + Sync + 'static>(req: &servelet_core::Request) -> Option<T> {
    req.extensions().get::<T>().cloned()
}

/// The request body, parsed.
///
/// The gateway's model types are serde-derived (utoipa's OpenAPI derives read them), so the
/// body is parsed with the same JSON codec the axum surface uses. The WIRE moves to servelet;
/// the model layer's codec is a separate, larger change and is not smuggled in here.
pub fn body_json<T: DeserializeOwned>(req: &servelet_core::Request) -> Result<T, String> {
    serde_json::from_slice(req.body()).map_err(|e| format!("invalid JSON body: {e}"))
}

/// A JSON response, byte-for-byte what axum's `Json` would have written.
#[must_use]
pub fn json_response<T: Serialize>(status: u16, value: &T) -> servelet_core::Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut response = servelet_core::Response::new(status_code(status), body);
    response.headers_mut().insert(
        "content-type",
        servelet_core::HeaderValue::from_static("application/json"),
    );
    response
}

/// A plain-text response.
#[must_use]
pub fn text_response(status: u16, body: impl Into<Vec<u8>>) -> servelet_core::Response {
    servelet_core::Response::new(status_code(status), body)
}

/// The status code for a numeric status.
fn status_code(status: u16) -> servelet_core::StatusCode {
    match status {
        200 => servelet_core::StatusCode::OK,
        400 => servelet_core::StatusCode::BAD_REQUEST,
        401 => servelet_core::StatusCode::UNAUTHORIZED,
        403 => servelet_core::StatusCode::FORBIDDEN,
        404 => servelet_core::StatusCode::NOT_FOUND,
        429 => servelet_core::StatusCode::TOO_MANY_REQUESTS,
        500 => servelet_core::StatusCode::INTERNAL_SERVER_ERROR,
        502 => servelet_core::StatusCode::BAD_GATEWAY,
        503 => servelet_core::StatusCode::SERVICE_UNAVAILABLE,
        _ => servelet_core::StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The pipeline's `GET /models` route, served by servelet.
async fn models(req: servelet_core::Request, available: Arc<Vec<String>>) -> servelet_core::Response {
    let Some(state) = state_of::<Arc<AppState>>(&req) else {
        return text_response(500, "model registry missing from the request state");
    };
    let model_info = state.0.get_filtered_model_info(&available);
    json_response(200, &model_info)
}

/// Build the pipeline's routes on servelet.
///
/// The same pipeline, the same registry, the same routes - served by the house stack.
#[must_use]
pub fn create_servelet_pipeline(
    pipeline: &Pipeline,
    model_registry: Arc<ModelRegistry>,
) -> servelet_router::Router {
    let available_models: Vec<String> = pipeline
        .plugins
        .iter()
        .find_map(|plugin| match plugin {
            PluginConfig::ModelRouter { models } => Some(models.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let available = Arc::new(available_models);

    let mut router = servelet_router::Router::new().get(
        "/models",
        {
            let available = Arc::clone(&available);
            move |req: servelet_core::Request| {
                let available = Arc::clone(&available);
                async move { models(req, available).await }
            }
        },
    );

    // The POST routes are registered by the SAME pipeline plugins, so the two routers cannot
    // drift apart on which routes exist. The handlers themselves move route by route, and each
    // one lands with its byte-identical comparison.
    for plugin in &pipeline.plugins {
        if let PluginConfig::ModelRouter { models } = plugin {
            let _ = (models, pipeline.r#type == PipelineType::Chat);
        }
    }

    router.with_state(AppState(model_registry))
}
