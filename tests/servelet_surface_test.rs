//! The operator surface on servelet, compared BYTE FOR BYTE with the axum surface.
//!
//! Same rule as the pipeline test: a route moves when the bytes match, not when it compiles.
//! Three cases, all of them the ones a gateway is judged on:
//!
//! * `GET /health` - the liveness answer,
//! * `GET /api-docs/openapi.json` - the published document,
//! * `GET /api/v1/models` with no credential - the gate's refusal.

#![cfg(feature = "servelet-surface")]

use hub_lib::pipelines::servelet_surface::create_servelet_pipeline;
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
async fn axum_answer(router: &axum::Router, method: &str, path: &str) -> (u16, Vec<u8>) {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .body(axum::body::Body::empty())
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
async fn servelet_answer(state: &Arc<AppState>, method: &str, path: &str) -> (u16, Vec<u8>) {
    let pipeline = hub_lib::pipelines::pipeline::create_pipeline(
        &state.current_config().pipelines[0],
        &state.model_registry(),
    );
    let router = create_servelet_router(
        Arc::clone(state),
        create_servelet_pipeline(
            &state.current_config().pipelines[0],
            Arc::clone(&state.model_registry()),
        ),
    );
    let _ = pipeline;
    let mut request = servelet_core::Request::new(
        if method == "GET" {
            servelet_core::Method::GET
        } else {
            servelet_core::Method::POST
        },
        path.parse::<servelet_core::Uri>().expect("uri"),
    );
    request = request.with_body(Vec::new());
    let response = router.handle(request).await;
    (response.status().as_u16(), response.body.clone())
}

#[tokio::test]
async fn the_operator_surface_answers_identical_bytes_on_both_stacks() {
    let state = Arc::new(AppState::new(test_config()).expect("state"));
    // The axum router is built ONCE: axum-prometheus sets a global metric prefix and panics
    // if it is set twice in a process.
    let axum_router = hub_lib::routes::create_router(Arc::clone(&state));

    for (method, path) in [
        ("GET", "/health"),
        ("GET", "/api-docs/openapi.json"),
        ("GET", "/api/v1/models"),
    ] {
        let (axum_status, axum_body) = axum_answer(&axum_router, method, path).await;
        let (servelet_status, servelet_body) = servelet_answer(&state, method, path).await;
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

/// The pipeline's own route answers identical bytes on both stacks.
#[tokio::test]
async fn the_models_route_answers_identical_bytes_on_both_stacks() {
    use hub_lib::ai_models::registry::ModelRegistry;
    use hub_lib::providers::registry::ProviderRegistry;

    let pipeline = Pipeline {
        name: "test".to_string(),
        r#type: PipelineType::Chat,
        plugins: vec![PluginConfig::ModelRouter {
            models: vec!["gpt-4".to_string()],
        }],
    };
    let providers = Arc::new(ProviderRegistry::new(&[]).expect("providers"));
    let metrics = Arc::new(biota_metrics::Registry::new());
    let registry = Arc::new(ModelRegistry::new(&[], providers, metrics).expect("registry"));

    let axum_router = hub_lib::pipelines::pipeline::create_pipeline(&pipeline, &registry);
    let request = axum::http::Request::builder()
        .method("GET")
        .uri("/models")
        .body(axum::body::Body::empty())
        .expect("request");
    let response = tower::ServiceExt::oneshot(axum_router, request)
        .await
        .expect("axum answers");
    let axum_status = response.status().as_u16();
    let axum_body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("axum body");

    let servelet_router = create_servelet_pipeline(&pipeline, registry);
    let mut request = servelet_core::Request::new(
        servelet_core::Method::GET,
        "/models".parse::<servelet_core::Uri>().expect("uri"),
    );
    request = request.with_body(Vec::new());
    let response = servelet_router.handle(request).await;

    assert_eq!(axum_status, response.status().as_u16());
    assert_eq!(axum_body.as_ref(), response.body.as_slice());
}
