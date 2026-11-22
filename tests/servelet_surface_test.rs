#![cfg(feature = "servelet-surface")]
//! The migration's acceptance criterion: a route served by servelet answers BYTE-FOR-BYTE like
//! the same route served by axum.
//!
//! This is the test that makes the port safe. A route moves when the bytes match, not when it
//! compiles.

use hub_lib::ai_models::registry::ModelRegistry;
use hub_lib::providers::registry::ProviderRegistry;
use hub_lib::types::{Pipeline, PipelineType, PluginConfig};
use hub_lib::pipelines::servelet_surface::create_servelet_pipeline;
use std::sync::Arc;

fn pipeline_with_models() -> Pipeline {
    Pipeline {
        name: "test".to_string(),
        r#type: PipelineType::Chat,
        plugins: vec![PluginConfig::ModelRouter {
            models: vec!["gpt-4".to_string()],
        }],
    }
}

#[tokio::test]
async fn the_models_route_answers_identical_bytes_on_both_stacks() {
    let pipeline = pipeline_with_models();
    let provider_registry = ProviderRegistry::new(&[]).expect("providers");
    let metrics = Arc::new(biota_metrics::Registry::new());
    let registry = Arc::new(
        ModelRegistry::new(&[], Arc::new(provider_registry), metrics).expect("registry"),
    );

    // --- axum ---
    let axum_router = hub_lib::pipelines::pipeline::create_pipeline(&pipeline, &registry);
    let axum_request = axum::http::Request::builder()
        .method("GET")
        .uri("/models")
        .body(axum::body::Body::empty())
        .expect("request");
    let axum_response = tower::ServiceExt::oneshot(axum_router, axum_request)
        .await
        .expect("axum answers");
    let axum_status = axum_response.status();
    let axum_body = axum::body::to_bytes(axum_response.into_body(), 1 << 20)
        .await
        .expect("axum body");

    // --- servelet ---
    let servelet_router = create_servelet_pipeline(&pipeline, registry);
    let mut servelet_request = servelet_core::Request::new(
        servelet_core::Method::GET,
        "/models".parse::<servelet_core::Uri>().expect("uri"),
    );
    servelet_request = servelet_request.with_body(Vec::new());
    let servelet_response = servelet_router.handle(servelet_request).await;

    assert_eq!(
        axum_status.as_u16(),
        servelet_response.status().as_u16(),
        "the two stacks answered with different statuses"
    );
    assert_eq!(
        axum_body.as_ref(),
        servelet_response.body.as_slice(),
        "the two stacks answered with different bytes"
    );
}
