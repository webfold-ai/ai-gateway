//! The gateway's server, on the house HTTP stack.
//!
//! This is the operator surface: the routes that are not a model's pipeline - `/health`,
//! `/metrics`, `/api-docs/openapi.json` - plus the API-key gate that guards `/api/v1`.
//! The pipeline itself lives in [`crate::pipelines::servelet_surface`], and this router
//! NESTS it under `/api/v1`, exactly as the axum router does.
//!
//! The gate is a servelet LAYER, which is the axum `middleware::from_fn` shape: a function that
//! transforms the handler. The axum gate is `from_fn_with_state(state, auth_middleware)`; this
//! is the same rule with servelet's types - the request in, the response out, and the handler
//! called only when the request is admitted.
//!
//! The rule the layer enforces is the same rule the axum layer enforces:
//!
//! * a path outside `/api/v1` is admitted without a credential (the operator surface is not
//!   behind the API key),
//! * a request under `/api/v1` with no `Bearer` credential is refused with 401,
//! * the platform proxy's private bearer is accepted only together with a valid
//!   `x-ptyktos-tenant` header,
//! * any other credential is looked up in the API-key table, and an unknown key is 401.

use crate::state::AppState;
use servelet_core::{Request, Response, StatusCode};
use servelet_router::BoxHandler;
use std::sync::Arc;

/// The gate's decision for one request.
enum Admission {
    /// Admitted: the credential is good (or the path needs none).
    Admitted,
    /// Refused, with this status.
    Refused(StatusCode),
}

/// The bearer token out of a request's `Authorization` header.
fn bearer_from_headers(req: &Request) -> Option<String> {
    let value = req.headers().get("authorization")?.to_str().ok()?;
    let prefix = "Bearer ";
    if value.len() <= prefix.len() || !value.starts_with(prefix) {
        return None;
    }
    Some(value[prefix.len()..].to_string())
}

/// The tenant header, trimmed.
fn tenant_header(req: &Request) -> Option<String> {
    req.headers()
        .get("x-ptyktos-tenant")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// Constant-time comparison of two hex strings.
fn ct_eq_hex(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.as_bytes().iter().zip(b.as_bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// The gate: one request in, one decision out.
fn admit(state: &AppState, req: &Request) -> Admission {
    if !req.uri().path().starts_with("/api/v1") {
        return Admission::Admitted;
    }
    let Some(raw_key) = bearer_from_headers(req) else {
        return Admission::Refused(StatusCode::UNAUTHORIZED);
    };
    if let Some(expected) = state.platform_token.as_deref() {
        if ct_eq_hex(expected, &raw_key) {
            // The trusted platform proxy presents its private bearer WITH a verified tenant
            // header. Without a valid tenant, the credential is not usable.
            return match tenant_header(req) {
                Some(tenant) if crate::auth::valid_platform_tenant(&tenant) => Admission::Admitted,
                _ => Admission::Refused(StatusCode::UNAUTHORIZED),
            };
        }
    }
    // Any other credential is an API key from the table: the SAME resolution the axum gate
    // does (one HMAC plus one lookup), so the two stacks cannot drift on what a valid key is.
    if state
        .api_keys
        .resolve(&raw_key, &state.api_keys_secret)
        .is_some()
    {
        Admission::Admitted
    } else {
        Admission::Refused(StatusCode::UNAUTHORIZED)
    }
}

/// The API-key gate as a servelet layer.
fn auth_layer(state: Arc<AppState>) -> impl Fn(BoxHandler) -> BoxHandler + Send + Sync + 'static {
    move |inner: BoxHandler| {
        let state = Arc::clone(&state);
        let handler: BoxHandler = Arc::new(move |req: Request| {
            let state = Arc::clone(&state);
            let inner = Arc::clone(&inner);
            Box::pin(async move {
                match admit(&state, &req) {
                    Admission::Admitted => inner(req).await,
                    Admission::Refused(status) => Response::new(status, Vec::new()),
                }
            })
        });
        handler
    }
}

/// The operator surface, plus the pipeline nested under `/api/v1`.
#[must_use]
pub fn create_servelet_router(
    state: Arc<AppState>,
    pipeline: servelet_router::Router,
) -> servelet_router::Router {
    let health = |_req: Request| async {
        let mut response = Response::new(StatusCode::OK, "Working!".to_string());
        response.headers_mut().insert(
            "content-type",
            servelet_core::HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        response
    };
    let openapi = |_req: Request| async {
        let body = serde_json::to_vec(&crate::openapi::get_openapi_spec())
            .unwrap_or_else(|_| b"{}".to_vec());
        let mut response = Response::new(StatusCode::OK, body);
        response.headers_mut().insert(
            "content-type",
            servelet_core::HeaderValue::from_static("application/json"),
        );
        response
    };
    servelet_router::Router::new()
        .get("/health", health)
        .get("/api-docs/openapi.json", openapi)
        .nest("/api/v1", pipeline)
        .layer(auth_layer(state))
}
