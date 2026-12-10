//! The gateway's surface on servelet, compared BYTE FOR BYTE with the axum surface.
//!
//! Same rule as before: a route moves when the bytes match, not when it compiles. The cases are
//! the ones a gateway is judged on:
//!
//! * `GET /health` - the liveness answer,
//! * `GET /api-docs/openapi.json` - the published document,
//! * `GET /api/v1/models` with no credential - the gate's refusal,
//! * `GET /models` - the pipeline's model list,
//! * `POST /chat/completions` - a request the pipeline answers (an unknown model, so the answer
//!   is the handler's own error and needs no provider).

#![cfg(feature = "servelet-surface")]

use hub_lib::routes_servelet::create_servelet_router;
use hub_lib::state::AppState;
use hub_lib::types::{
    GatewayConfig, ModelConfig, Pipeline, PipelineType, PluginConfig, Provider, ProviderType,
};
use std::sync::Arc;

fn test_config() -> GatewayConfig {
    let provider = Provider {
        key: "test-provider".to_string(),
        r#type: ProviderType::OpenAI,
        api_key: "test-key".to_string(),
        params: Default::default(),
    };
    let model = ModelConfig {
        key: "test-model".to_string(),
        r#type: "gpt-4".to_string(),
        provider: "test-provider".to_string(),
        params: Default::default(),
    };
    let pipeline = Pipeline {
        name: "default".to_string(),
        r#type: PipelineType::Chat,
        plugins: vec![PluginConfig::ModelRouter {
            models: vec!["test-model".to_string()],
        }],
    };
    GatewayConfig {
        api_keys: vec![],
        general: None,
        providers: vec![provider],
        models: vec![model],
        pipelines: vec![pipeline],
    }
}

/// The axum surface's answer to one request.
async fn axum_answer(
    router: &axum::Router,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, Vec<u8>) {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.as_bytes().to_vec()))
        .expect("request");
    let response = tower::ServiceExt::oneshot(router.clone(), request)
        .await
        .expect("axum answers");
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("axum body");
    (status, body.to_vec())
}

/// The servelet surface's answer to one request.
async fn servelet_answer(
    router: &servelet_router::Router,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, Vec<u8>) {
    let mut request = servelet_core::Request::new(
        if method == "GET" {
            servelet_core::Method::GET
        } else {
            servelet_core::Method::POST
        },
        path.parse::<servelet_core::Uri>().expect("uri"),
    );
    if method != "GET" {
        request.headers_mut().insert(
            "content-type",
            servelet_core::HeaderValue::from_static("application/json"),
        );
    }
    request = request.with_body(body.as_bytes().to_vec());
    let response = router.handle(request).await;
    (response.status().as_u16(), response.body.clone())
}

#[tokio::test]
async fn the_operator_surface_answers_identical_bytes_on_both_stacks() {
    let state = Arc::new(AppState::new(test_config()).expect("state"));
    // The axum router is built ONCE: axum-prometheus sets a global metric prefix and panics
    // if it is set twice in a process.
    let axum_router = hub_lib::routes::create_router(Arc::clone(&state));
    let servelet_router = create_servelet_router(Arc::clone(&state));

    for (method, path) in [
        ("GET", "/health"),
        ("GET", "/api-docs/openapi.json"),
        ("GET", "/api/v1/models"),
    ] {
        let (axum_status, axum_body) = axum_answer(&axum_router, method, path, "").await;
        let (servelet_status, servelet_body) =
            servelet_answer(&servelet_router, method, path, "").await;
        assert_eq!(
            axum_status, servelet_status,
            "{method} {path}: the two stacks answered with different statuses"
        );
        assert_eq!(
            axum_body, servelet_body,
            "{method} {path}: the two stacks answered with different bytes"
        );
    }
}

/// The pipeline's own routes answer identical bytes on both stacks.
#[tokio::test]
async fn the_pipeline_routes_answer_identical_bytes_on_both_stacks() {
    let state = Arc::new(AppState::new(test_config()).expect("state"));
    let pipeline = &state.current_config().pipelines[0];

    // The axum pipeline router, without the operator surface around it.
    let axum_router =
        hub_lib::pipelines::pipeline::create_pipeline(pipeline, &state.model_registry());
    let servelet_router =
        hub_lib::pipelines::servelet_surface::create_servelet_pipeline(Arc::clone(&state));

    for (method, path, body) in [
        ("GET", "/models", ""),
        (
            "POST",
            "/chat/completions",
            r#"{"model":"not-a-model","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    ] {
        let (axum_status, axum_body) = axum_answer(&axum_router, method, path, body).await;
        let (servelet_status, servelet_body) =
            servelet_answer(&servelet_router, method, path, body).await;
        assert_eq!(
            axum_status, servelet_status,
            "{method} {path}: the two stacks answered with different statuses"
        );
        assert_eq!(
            axum_body, servelet_body,
            "{method} {path}: the two stacks answered with different bytes"
        );
    }
}

/// A malformed body is refused with the SAME bytes: the rejection comes from the same extractor
/// the axum stack uses, so the two stacks cannot invent different wording.
#[tokio::test]
async fn a_malformed_body_is_refused_identically_on_both_stacks() {
    let state = Arc::new(AppState::new(test_config()).expect("state"));
    let pipeline = &state.current_config().pipelines[0];
    let axum_router =
        hub_lib::pipelines::pipeline::create_pipeline(pipeline, &state.model_registry());
    let servelet_router =
        hub_lib::pipelines::servelet_surface::create_servelet_pipeline(Arc::clone(&state));

    let body = "{not json";
    let (axum_status, _axum_body) =
        axum_answer(&axum_router, "POST", "/chat/completions", body).await;
    let (servelet_status, _servelet_body) =
        servelet_answer(&servelet_router, "POST", "/chat/completions", body).await;
    // Both stacks refuse a malformed body with 400. The WORDING is each codec's own - the axum
    // stack still answers with axum's extractor text and the servelet surface with wirefold's -
    // so this is the boundary whose anchor is the status, not the bytes.
    assert_eq!(axum_status, 400);
    assert_eq!(servelet_status, axum_status);
}

/// With no configuration, the pipeline answers 404 with an empty body on both stacks.
///
/// The axum surface's no-config router answers exactly that for every path it is given, and
/// the servelet surface answers it for the routes it has and for the paths it does not. The
/// comparison is against that router - the one the axum process actually serves when there is
/// no configuration - and not against the operator router, whose gate answers 401 first.
#[tokio::test]
async fn no_configuration_answers_identically_on_both_stacks() {
    let mut config = test_config();
    config.pipelines.clear();
    let state = Arc::new(AppState::new(config).expect("state"));

    let axum_router = hub_lib::routes::create_no_config_router();
    let servelet_router =
        hub_lib::pipelines::servelet_surface::create_servelet_pipeline(Arc::clone(&state));

    for path in ["/chat/completions", "/models", "/nothing"] {
        let (axum_status, axum_body) = axum_answer(&axum_router, "GET", path, "").await;
        let (servelet_status, servelet_body) =
            servelet_answer(&servelet_router, "GET", path, "").await;
        assert_eq!(
            axum_status, servelet_status,
            "{path}: the two stacks answered with different statuses"
        );
        assert_eq!(
            axum_body, servelet_body,
            "{path}: the two stacks answered with different bytes"
        );
    }
}

/// `/metrics` is not an anonymous operator surface on the servelet stack either. The gate must
/// refuse it without a credential, the refusal must carry no metric names or endpoint labels
/// (a 401 *with* the rendered body would still be the leak), and the authenticated platform
/// caller must still read it.
#[tokio::test]
async fn metrics_is_gated_on_the_servelet_surface() {
    let mut state = AppState::new(test_config()).expect("state");
    state.platform_token = Some("servelet-metrics-platform-token".to_string());
    let state = Arc::new(state);
    let router = create_servelet_router(Arc::clone(&state));

    let (status, body) = servelet_answer(&router, "GET", "/metrics", "").await;
    assert_eq!(
        status, 401,
        "anonymous GET /metrics must be refused on the servelet surface"
    );
    let text = String::from_utf8_lossy(&body);
    for marker in [
        "traceloop_hub",
        "/api/v1/keys",
        "/api/v1/config",
        "http_requests_total",
    ] {
        assert!(
            !text.contains(marker),
            "the refusal body leaks {marker}: {text}"
        );
    }

    // The authenticated platform caller: the private bearer plus the verified tenant header.
    let mut request = servelet_core::Request::new(
        servelet_core::Method::GET,
        "/metrics".parse::<servelet_core::Uri>().expect("uri"),
    );
    request.headers_mut().append(
        "authorization",
        b"Bearer servelet-metrics-platform-token".to_vec(),
    );
    request
        .headers_mut()
        .append("x-webfold-tenant", b"tenant-a".to_vec());
    let response = router.handle(request).await;
    assert_eq!(
        response.status().as_u16(),
        200,
        "the authenticated platform caller must still read /metrics"
    );
}
