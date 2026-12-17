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
//! * a path outside `/api/v1` and `/metrics` is admitted without a credential (`/health` and
//!   `/api-docs/openapi.json` are the operator surface; `/metrics` is NOT one - its body lists
//!   internal endpoint labels and cross-tenant counters, so it is guarded exactly like `/api/v1`),
//! * a request under `/api/v1` with no `Bearer` credential is refused with 401,
//! * the platform proxy's private bearer is accepted only together with a valid
//!   `x-webfold-tenant` header (the previous name `x-ptyktos-tenant` is accepted through 0.11.x, marked
//!   by the response header `x-webfold-deprecation` and a once-per-process warning, and refused from
//!   0.12.0; two headers that disagree, or one that is not readable text, are refused),
//! * any other credential is looked up in the API-key table, and an unknown key is 401.

use crate::state::AppState;
use servelet_core::{Request, Response, StatusCode};
use servelet_router::BoxHandler;
use std::sync::Arc;

/// The gate's decision for one request.
enum Admission {
    /// Admitted: the credential is good (or the path needs none). The credential is attached to
    /// the request the way the axum gate attaches it, so a handler that reads it sees the same
    /// tenant on both stacks.
    ///
    /// The flag is true when the caller used ONLY the deprecated tenant header: the response then
    /// carries `x-webfold-deprecation`, the same per-response marker the axum gate sets.
    Admitted(Option<crate::auth::Credential>, bool),
    /// Refused, with this status.
    Refused(StatusCode),
    /// Refused, with this status and a body that names the reason (the removed deprecated header).
    RefusedWith(StatusCode, &'static str),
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

/// One tenant header as the gate saw it: every value sent under that name, so a header that is
/// present but not UTF-8, or sent twice with different values, is `Invalid`, never `Absent`.
fn tenant_header<'a>(req: &'a Request, name: &str) -> crate::auth::TenantHeader<'a> {
    crate::auth::TenantHeader::from_values(req.headers().get_all(name).iter().map(|v| v.to_str()))
}

/// Warn once per process that a caller still uses the deprecated tenant header (the per-response
/// marker `x-webfold-deprecation` is set on every such response; this is the operator's log line).
fn warn_deprecated_tenant_header() {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            header = crate::auth::DEPRECATED_TENANT_HEADER,
            "deprecated tenant header used; send {}",
            crate::auth::TENANT_HEADER
        );
    }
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
    let path = req.uri().path();
    if !(path.starts_with("/api/v1") || path == "/metrics") {
        return Admission::Admitted(None, false);
    }
    let Some(raw_key) = bearer_from_headers(req) else {
        return Admission::Refused(StatusCode::UNAUTHORIZED);
    };
    if let Some(expected) = state.platform_token.as_deref()
        && ct_eq_hex(expected, &raw_key)
    {
        // The trusted platform proxy presents its private bearer WITH a verified tenant
        // header. Without a valid tenant, the credential is not usable.
        let new = tenant_header(req, crate::auth::TENANT_HEADER);
        let old = tenant_header(req, crate::auth::DEPRECATED_TENANT_HEADER);
        return match crate::auth::platform_tenant_at(new, old, state.accept_deprecated_tenant_header) {
            crate::auth::PlatformTenant::OldHeaderRemoved => {
                tracing::warn!(header = crate::auth::DEPRECATED_TENANT_HEADER, "{}", crate::auth::OLD_HEADER_REMOVED_MESSAGE);
                Admission::RefusedWith(StatusCode::UNAUTHORIZED, crate::auth::OLD_HEADER_REMOVED_MESSAGE)
            }
            crate::auth::PlatformTenant::Tenant { tenant, deprecated } => {
                if deprecated {
                    warn_deprecated_tenant_header();
                }
                Admission::Admitted(
                    Some(crate::auth::Credential {
                        tenant_id: tenant,
                        allowed_models: None,
                    }),
                    deprecated,
                )
            }
            _ => Admission::Refused(StatusCode::UNAUTHORIZED),
        };
    }
    // Any other credential is an API key from the table: the SAME resolution the axum gate
    // does (one HMAC plus one lookup), so the two stacks cannot drift on what a valid key is.
    match state.api_keys.resolve(&raw_key, &state.api_keys_secret) {
        Some(credential) => Admission::Admitted(Some(credential.clone()), false),
        None => Admission::Refused(StatusCode::UNAUTHORIZED),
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
                    Admission::Admitted(credential, deprecated) => {
                        let mut req = req;
                        if let Some(credential) = credential {
                            req.extensions_mut()
                                .insert(crate::auth::AuthedCredential(credential));
                        }
                        let mut response = inner(req).await;
                        if deprecated {
                            response.headers_mut().insert(
                                crate::auth::DEPRECATION_HEADER,
                                crate::auth::DEPRECATION_NOTICE,
                            );
                        }
                        response
                    }
                    Admission::Refused(status) => Response::new(status, Vec::new()),
                    Admission::RefusedWith(status, reason) => Response::new(status, reason.as_bytes().to_vec()),
                }
            })
        });
        handler
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::tests::{GATE_CASES, state_with_platform_token};
    use servelet_core::Method;

    /// The servelet gate, driven through the real layer: the same table the axum gate is tested with
    /// (`auth::tests::GATE_CASES`), so the transitional rule cannot drift into "accepts anything" on
    /// one stack only.
    #[tokio::test]
    async fn the_servelet_gate_follows_the_tenant_header_table() {
        // the same table twice: inside the window (before 0.12.0) and after the cutoff (from 0.12.0)
        for (accept_old, when) in [(true, "window"), (false, "after the 0.12.0 cutoff")] {
          for case in GATE_CASES {
            let expect = if accept_old { case.expect } else { case.after_cutoff() };
            let state = state_with_platform_token(accept_old);
            let inner: BoxHandler = Arc::new(|req: Request| {
                Box::pin(async move {
                    let tenant = req
                        .extensions
                        .get::<crate::auth::AuthedCredential>()
                        .map(|c| c.0.tenant_id.clone())
                        .unwrap_or_default();
                    Response::new(StatusCode::OK, tenant.into_bytes())
                })
            });
            let handler = auth_layer(state)(inner);
            let mut req = Request::new(Method::GET, "/api/v1/ping".parse().expect("uri"));
            req.headers_mut().append("authorization", b"Bearer platform-token-for-gate-tests".to_vec());
            for (name, value) in case.headers {
                req.headers_mut().append(*name, value.to_vec());
            }
            let response = handler(req).await;
            let marker = response.headers().get(crate::auth::DEPRECATION_HEADER).is_some();
            match expect {
                Some((tenant, deprecated)) => {
                    assert_eq!(response.status, StatusCode::OK, "servelet gate ({when}), {}", case.name);
                    assert_eq!(marker, deprecated, "servelet gate deprecation marker ({when}), {}", case.name);
                    assert_eq!(response.body.as_slice(), tenant.as_bytes(), "servelet gate tenant ({when}), {}", case.name);
                }
                None => {
                    assert_eq!(response.status, StatusCode::UNAUTHORIZED, "servelet gate ({when}), {}", case.name);
                    assert!(!marker, "a refused request carries no deprecation marker ({when}), {}", case.name);
                    // after the cutoff a well-formed old header is refused WITH the named reason
                    if !accept_old && matches!(case.name, "old header only" | "both agree") {
                        assert_eq!(response.body.as_slice(), crate::auth::OLD_HEADER_REMOVED_MESSAGE.as_bytes(), "servelet gate names the removal ({when}), {}", case.name);
                    }
                }
            }
          }
        }
    }

    /// An ordinary API-key request never reads the tenant headers at all.
    #[test]
    fn an_api_key_request_is_not_given_a_tenant_by_a_header() {
        let state = state_with_platform_token(true);
        let mut req = Request::new(Method::GET, "/api/v1/ping".parse().expect("uri"));
        req.headers_mut().append("authorization", b"Bearer not-the-platform-token".to_vec());
        req.headers_mut().append(crate::auth::TENANT_HEADER, b"tenant-a".to_vec());
        assert!(matches!(admit(&state, &req), Admission::Refused(StatusCode::UNAUTHORIZED)));
    }
}

/// A tracing layer: one span per request, the way the axum surface's TraceLayer had one.
///
/// The span carries the method, the path and the status - the three things the axum surface's
/// spans carried - so a log line reads the same on both stacks.
fn tracing_layer() -> impl Fn(BoxHandler) -> BoxHandler + Send + Sync + 'static {
    move |inner: BoxHandler| {
        let handler: BoxHandler = Arc::new(move |req: Request| {
            let inner = Arc::clone(&inner);
            let method = req.method.as_str().to_string();
            let path = crate::redact::redact(req.uri.path());
            Box::pin(async move {
                let started = std::time::Instant::now();
                let response = inner(req).await;
                tracing::info!(
                    method = %method,
                    path = %path,
                    status = response.status.as_u16(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "request"
                );
                response
            })
        });
        handler
    }
}

/// The HTTP-level metrics layer.
///
/// The axum surface published its request counts and latencies through axum-prometheus; this
/// layer publishes the same two measurements into the SAME registry the `/metrics` endpoint
/// already renders, so a scraper sees one exposition with the HTTP numbers and the application
/// numbers side by side - the axum surface's two sources, in one.
fn metrics_layer(
    state: Arc<AppState>,
) -> impl Fn(BoxHandler) -> BoxHandler + Send + Sync + 'static {
    move |inner: BoxHandler| {
        let state = Arc::clone(&state);
        let handler: BoxHandler = Arc::new(move |req: Request| {
            let state = Arc::clone(&state);
            let inner = Arc::clone(&inner);
            Box::pin(async move {
                let started = std::time::Instant::now();
                let method = req.method.as_str().to_string();
                let path = crate::redact::redact(req.uri.path());
                let response = inner(req).await;
                let status = response.status.as_u16().to_string();
                let elapsed = started.elapsed().as_secs_f64();
                state.app_metrics.counter_with(
                    "gateway_http_requests_total",
                    &[
                        ("method", method.as_str()),
                        ("path", path.as_str()),
                        ("status", status.as_str()),
                    ],
                );
                state
                    .app_metrics
                    .histogram_with(
                        "gateway_http_request_duration_seconds",
                        [
                            0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
                        ],
                        &[("method", method.as_str()), ("path", path.as_str())],
                    )
                    .observe(elapsed);
                response
            })
        });
        handler
    }
}

/// The operator surface, plus the pipeline nested under `/api/v1`.
#[must_use]
pub fn create_servelet_router(state: Arc<AppState>) -> servelet_router::Router {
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
    let metrics_state = Arc::clone(&state);
    let metrics = move |_req: Request| {
        let state = Arc::clone(&metrics_state);
        async move {
            // The application-level metrics (the Ptyktos-native renderer) are here. The
            // HTTP-level metrics the axum surface publishes come from axum-prometheus, which
            // has no servelet equivalent yet - that gap is named, not hidden.
            let out = state.app_metrics.render();
            let mut response = Response::new(StatusCode::OK, out.into_bytes());
            response.headers_mut().insert(
                "content-type",
                servelet_core::HeaderValue::from_static("text/plain; version=0.0.4"),
            );
            response
        }
    };

    let pipeline = crate::pipelines::servelet_surface::create_servelet_pipeline(Arc::clone(&state));

    servelet_router::Router::new()
        .get("/health", health)
        .get("/metrics", metrics)
        .get("/api-docs/openapi.json", openapi)
        .nest("/api/v1", pipeline)
        .layer(tracing_layer())
        .layer(metrics_layer(Arc::clone(&state)))
        .layer(auth_layer(state))
}
