use crate::auth::auth_middleware;
use crate::state::AppState;
use axum::{
    Json, Router, body::Body, extract::Request, http::StatusCode, middleware::from_fn_with_state,
    response::Response, routing::get, routing::post,
};
use axum_prometheus::PrometheusMetricLayerBuilder;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tower::{Service, ServiceExt};
use tracing::{debug, warn};

pub fn create_router(state: Arc<AppState>) -> Router {
    let (prometheus_layer, metric_handle) = PrometheusMetricLayerBuilder::new()
        .with_ignore_patterns(&["/metrics", "/health"])
        .with_prefix("traceloop_hub")
        .with_default_metrics()
        .build_pair();

    // `biota_metrics::Registry` — the unified Ptyktos metrics surface
    // that fleet-daemon already uses for its dialkey-published `/metrics`. Same render format
    // (Prometheus text exposition); appended to the axum-prometheus output so existing
    // scrapers still see HTTP-level metrics (request counts, latency) AND application-level
    // metrics (chat completions, tokens, ProviderPool latency fusion) on the same endpoint.
    // The Ptyktos-native renderer is the one this stack is converging on — see
    // `Ptyktos/fleet-daemon/src/main.rs:60-65` for the canonical pattern (and the
    // `Arc<Registry>` shape, which is what we hold here).
    let app_metrics = state.app_metrics.clone();

    // Create a dynamic service that forwards to the current pipeline router
    let dynamic_service = DynamicPipelineService::new(state.clone());

    let metrics_handle = metric_handle;
    let app_metrics_for_route = app_metrics.clone();
    Router::new()
        .nest_service("/api/v1", dynamic_service)
        .route("/health", get(|| async { "Working!" }))
        .route(
            "/metrics",
            get(move || {
                let mut out = metrics_handle.render();
                let app = app_metrics_for_route.render();
                if !app.is_empty() {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push('\n');
                    out.push_str(&app);
                }
                async move { out }
            }),
        )
        // Add OpenAPI documentation endpoints
        .route(
            "/api-docs/openapi.json",
            get(|| async { Json(crate::openapi::get_openapi_spec()) }),
        )
        // Phase 2.1 (RFC 0023): API key auth middleware. Path-scoped inside the
        // middleware itself — `/api/v1/*` and `/metrics` require auth, the operator
        // surfaces (`/health`, `/api-docs/openapi.json`) bypass it. `/metrics` is not an
        // operator surface: it lists internal endpoint labels and cross-tenant counters.
        .route_layer(from_fn_with_state(state.clone(), auth_middleware))
        .layer(prometheus_layer)
        .with_state(state)
    // artifact_routes merge TEMPORARILY disabled: it depends on
    // conduit::artifact, which conduit itself has disabled upstream
    // (conduit/src/lib.rs) because it pulls in `bedrock`, currently
    // broken by unrelated iotadb API drift. Restore both together once
    // that's fixed -- see conduit/src/lib.rs for the tracking comment.
    // .merge(crate::artifact_routes::router())
}

/// A service that dynamically forwards requests to the current pipeline router
#[derive(Clone)]
pub struct DynamicPipelineService {
    state: Arc<AppState>,
}

impl DynamicPipelineService {
    pub fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }
}

impl Service<Request<Body>> for DynamicPipelineService {
    type Response = Response;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        let state = self.state.clone();

        Box::pin(async move {
            // Get the current dynamic router
            let current_router = create_dynamic_pipeline_router(state);

            // Forward the request to the current router
            match current_router.oneshot(request).await {
                Ok(response) => Ok(response),
                Err(_) => {
                    // Create a 500 error response
                    let response = Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .body(Body::empty())
                        .unwrap();
                    Ok(response)
                }
            }
        })
    }
}

/// Creates a dynamic pipeline router that can rebuild itself when configuration changes
pub fn create_dynamic_pipeline_router(state: Arc<AppState>) -> Router {
    // With the simplified approach, we always have a current router available
    debug!("Using current pipeline router");
    // Extract the router from the Arc for compatibility with the expected return type
    Arc::try_unwrap(state.get_current_router()).unwrap_or_else(|arc_router| (*arc_router).clone())
}

// Removed build_pipeline_router_from_config - now handled in AppState::build_router_for_config

/// Creates a router that explicitly handles API endpoints when no configuration is available
pub fn create_no_config_router() -> Router {
    debug!("Creating no-config fallback router");
    Router::new()
        .route("/chat/completions", post(no_config_handler))
        .route("/completions", post(no_config_handler))
        .route("/embeddings", post(no_config_handler))
        .fallback(no_config_handler)
}

/// Handler that returns 404 when no configuration is available
async fn no_config_handler() -> Result<Json<serde_json::Value>, StatusCode> {
    warn!("No configuration available - returning 404 Not Found");
    Err(StatusCode::NOT_FOUND)
}
