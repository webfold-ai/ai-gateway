//! Regression: `/metrics` is not an anonymous endpoint.
//!
//! The Prometheus body carries per-endpoint request labels (including internal
//! `/api/v1/*` paths), which is an endpoint-existence oracle, plus every
//! tenant's traffic counters. It must require the same credentials as
//! `/api/v1`, so an unauthenticated scrape gets 401 instead of 200.
//!
//! The assertions check the LEAK VECTOR, not only the status code: a 401 that
//! still rendered the Prometheus body would pass a status-only test and fail
//! these. The positive cases show the fix keeps the endpoint usable for both
//! credential modes (the platform proxy's private bearer + verified tenant
//! header, and a configured API key).
//!
//! One router per process: `axum-prometheus` sets its metric prefix globally and
//! panics on a second `create_router`, so the tests share one `TestServer`.

use axum::http::StatusCode;
use axum_test::TestServer;
use hub_lib::auth::{ApiKeyEntry, ApiKeyTable, derive_hmac_key};
use hub_lib::state::AppState;
use hub_lib::types::GatewayConfig;
use std::sync::{Arc, OnceLock};

const PLATFORM_TOKEN: &str = "metrics-test-platform-token";
const TENANT: &str = "tenant-a";

/// Server secret and raw API key for the API-key case. The digest is
/// `HMAC-SHA256(HMAC-SHA256(SHA256(SHA256(secret)), "auth/api-key"), raw_key)`,
/// computed out-of-band with a standard HMAC library - the same derivation
/// `ApiKeyTable::resolve` performs.
const API_KEY_SECRET: &str = "metrics-test-server-secret";
const API_KEY_RAW: &str = "metrics-test-api-key";
const API_KEY_DIGEST: &str = "a27bed1f5857b6f98b618b93c6d86d0ff63825946ff2764ad99c06caa86c855e";

/// Names that appear only in the rendered metrics body: the HTTP metric prefix,
/// two internal endpoint labels, and a traffic-counter name.
const LEAK_MARKERS: &[&str] = &[
    "traceloop_hub",
    "/api/v1/keys",
    "/api/v1/config",
    "http_requests_total",
];

fn server() -> &'static TestServer {
    static SERVER: OnceLock<TestServer> = OnceLock::new();
    SERVER.get_or_init(|| {
        let mut state = AppState::new(GatewayConfig::default()).expect("build AppState");
        // The same fields startup fills from AI_GATEWAY_PLATFORM_TOKEN and
        // API_KEY_SERVER_SECRET; setting them here keeps the test independent
        // of the process environment.
        state.platform_token = Some(PLATFORM_TOKEN.to_string());
        state.api_keys = Arc::new(ApiKeyTable::from_config(
            &[ApiKeyEntry {
                tenant_id: TENANT.to_string(),
                key_digest_hex: API_KEY_DIGEST.to_string(),
                allowed_models: None,
            }],
            API_KEY_SECRET,
        ));
        state.api_keys_secret = derive_hmac_key(API_KEY_SECRET);
        TestServer::new(hub_lib::routes::create_router(Arc::new(state))).expect("build TestServer")
    })
}

fn assert_no_metrics_leak(body: &str, case: &str) {
    for marker in LEAK_MARKERS {
        assert!(
            !body.contains(marker),
            "{case}: the response leaks `{marker}`: {body}"
        );
    }
}

#[tokio::test]
async fn metrics_without_credentials_is_unauthorized_and_leaks_nothing() {
    let response = server().get("/metrics").await;
    assert_eq!(
        response.status_code(),
        StatusCode::UNAUTHORIZED,
        "anonymous GET /metrics must be refused"
    );
    assert_no_metrics_leak(&response.text(), "anonymous");
}

#[tokio::test]
async fn metrics_with_an_unknown_bearer_is_unauthorized_and_leaks_nothing() {
    let response = server()
        .get("/metrics")
        .add_header("Authorization", "Bearer not-a-real-key")
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::UNAUTHORIZED,
        "GET /metrics with an unknown key must be refused"
    );
    assert_no_metrics_leak(&response.text(), "unknown bearer");
}

#[tokio::test]
async fn metrics_platform_token_without_a_tenant_is_unauthorized() {
    let response = server()
        .get("/metrics")
        .add_header("Authorization", format!("Bearer {PLATFORM_TOKEN}"))
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::UNAUTHORIZED,
        "the platform bearer alone is not a tenant identity"
    );
    assert_no_metrics_leak(&response.text(), "platform bearer without tenant");
}

#[tokio::test]
async fn metrics_is_served_to_the_authenticated_platform_caller() {
    let response = server()
        .get("/metrics")
        .add_header("Authorization", format!("Bearer {PLATFORM_TOKEN}"))
        .add_header("x-webfold-tenant", TENANT)
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "an authenticated platform caller must still read /metrics"
    );
}

#[tokio::test]
async fn metrics_is_served_to_a_configured_api_key() {
    let response = server()
        .get("/metrics")
        .add_header("Authorization", format!("Bearer {API_KEY_RAW}"))
        .await;
    assert_eq!(
        response.status_code(),
        StatusCode::OK,
        "a configured API key must still read /metrics"
    );
}

#[tokio::test]
async fn configured_key_cannot_claim_another_identity() {
    for (header, value) in [
        ("x-webfold-tenant", "tenant-b"),
        ("x-ptyktos-tenant", TENANT),
    ] {
        let response = server()
            .get("/metrics")
            .add_header("Authorization", format!("Bearer {API_KEY_RAW}"))
            .add_header(header, value)
            .await;
        assert_eq!(response.status_code(), StatusCode::UNAUTHORIZED);
        assert_no_metrics_leak(&response.text(), "ambiguous identity");
    }
}

#[tokio::test]
async fn health_stays_an_anonymous_operator_surface() {
    let response = server().get("/health").await;
    assert_eq!(response.status_code(), StatusCode::OK);
    assert_eq!(response.text(), "Working!");
}
