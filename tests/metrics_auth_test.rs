//! Regression: `/metrics` is not an anonymous endpoint.
//!
//! The Prometheus body carries per-endpoint request labels (including internal
//! `/api/v1/*` paths), which is an endpoint-existence oracle, plus every
//! tenant's traffic counters. It must require the same credentials as
//! `/api/v1`, so an unauthenticated scrape gets 401 instead of 200.
//!
//! The positive cases show the fix keeps the endpoint usable: the trusted
//! platform proxy (private bearer + verified tenant header) still reads it.
//!
//! One router per process: `axum-prometheus` sets its metric prefix globally and
//! panics on a second `create_router`, so the tests share one `TestServer`.

use axum::http::StatusCode;
use axum_test::TestServer;
use hub_lib::state::AppState;
use hub_lib::types::GatewayConfig;
use std::sync::{Arc, OnceLock};

const PLATFORM_TOKEN: &str = "metrics-test-platform-token";

fn server() -> &'static TestServer {
    static SERVER: OnceLock<TestServer> = OnceLock::new();
    SERVER.get_or_init(|| {
        let mut state = AppState::new(GatewayConfig::default()).expect("build AppState");
        // The field is the same one startup fills from AI_GATEWAY_PLATFORM_TOKEN;
        // setting it here keeps the test independent of the process environment.
        state.platform_token = Some(PLATFORM_TOKEN.to_string());
        TestServer::new(hub_lib::routes::create_router(Arc::new(state))).expect("build TestServer")
    })
}

#[tokio::test]
async fn metrics_without_credentials_is_unauthorized() {
    let response = server().get("/metrics").await;
    assert_eq!(
        response.status_code(),
        StatusCode::UNAUTHORIZED,
        "anonymous GET /metrics must be refused, got {} with {} bytes",
        response.status_code(),
        response.text().len()
    );
}

#[tokio::test]
async fn metrics_with_an_unknown_bearer_is_unauthorized() {
    let response = server()
        .get("/metrics")
        .add_header("Authorization", "Bearer not-a-real-key")
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::UNAUTHORIZED,
        "GET /metrics with an unknown key must be refused"
    );
}

#[tokio::test]
async fn metrics_is_served_to_the_authenticated_platform_caller() {
    let response = server()
        .get("/metrics")
        .add_header("Authorization", format!("Bearer {PLATFORM_TOKEN}"))
        .add_header("x-ptyktos-tenant", "tenant-a")
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "an authenticated platform caller must still read /metrics"
    );
}

#[tokio::test]
async fn metrics_platform_token_still_needs_the_verified_tenant_header() {
    let response = server()
        .get("/metrics")
        .add_header("Authorization", format!("Bearer {PLATFORM_TOKEN}"))
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::UNAUTHORIZED,
        "the platform bearer alone is not a tenant identity"
    );
}

#[tokio::test]
async fn health_stays_an_anonymous_operator_surface() {
    let response = server().get("/health").await;
    assert_eq!(response.status_code(), StatusCode::OK);
    assert_eq!(response.text(), "Working!");
}
