//! T3 (TIM-SPEC.md Part 3, item 4 / Part 4.6): proves the `SwitchyardRouter` pipeline is
//! genuinely wired end-to-end, not just theoretically parsed from config.
//!
//! Honesty note on what this test does and does not prove: as of 2026-09-21 there is no cloud
//! provider API key reachable in the environment that ran this (checked: shell env, repo
//! `.env`/docker-compose, no running gateway process — see TIM-SPEC.md Part 3 item 4 for the
//! full account), and the doc-referenced local endpoint (`10.0.63.10:8081`, `modelfold`'s
//! `switchyard.rs` module doc) was directly tested and is unreachable (`No route to host` on
//! the whole box, not just that port, from this network). So this test cannot make a real
//! authenticated call to `api.minimax.io`/`api.moonshot.ai`/`open.bigmodel.cn`.
//!
//! What it *does* prove, for real, over a real bound TCP loopback listener (not a stub function
//! call): a `GatewayConfig` with a `PluginConfig::SwitchyardRouter` pipeline — built the same
//! way `config.yaml`'s new `switchyard` pipeline is — round-trips a `POST /chat/completions`
//! request through `AppState`'s real router, `switchyard_chat_completions`,
//! `Switchyard::route`, `ModelRegistry::get`, and `OpenAIProvider::chat_completions`'s real
//! `reqwest` HTTP client, to a real `wiremock` server and back, with the real response body
//! surfacing to the caller. This is the same wiremock-over-real-HTTP pattern already used for
//! "tested" in `src/providers/vertexai/tests.rs`/`openai/test.rs` in this repo — it validates
//! the switchyard plumbing itself, not any specific cloud vendor's live reachability.
//!
//! A companion `#[ignore]`d test below hits a real provider when a real key is exported,
//! following this repo's existing `RECORD_MODE`-style convention — run it manually once
//! credentials exist; it was not (and could not honestly be) run as part of this change.

use axum_test::TestServer;
use hub_lib::state::AppState;
use hub_lib::types::{
    GatewayConfig, ModelConfig, Pipeline, PipelineType, PluginConfig, Provider, ProviderType,
};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn switchyard_config(mock_base_url: &str) -> GatewayConfig {
    let mut provider_params = HashMap::new();
    provider_params.insert("base_url".to_string(), mock_base_url.to_string());

    let mut model_params = HashMap::new();
    // Same `tier` convention `build_switchyard` reads in `src/pipelines/pipeline.rs` and the
    // same value now set on the real `minimax-m3`/`kimi-k3`/`glm-4-6` entries in `config.yaml`.
    model_params.insert("tier".to_string(), "small".to_string());

    GatewayConfig {
        api_keys: vec![],
        general: None,
        providers: vec![Provider {
            key: "mock-openai-compatible".to_string(),
            r#type: ProviderType::OpenAI,
            api_key: "test-key".to_string(),
            params: provider_params,
        }],
        models: vec![ModelConfig {
            key: "mock-small-model".to_string(),
            r#type: "mock-small-model".to_string(),
            provider: "mock-openai-compatible".to_string(),
            params: model_params,
        }],
        pipelines: vec![Pipeline {
            name: "switchyard".to_string(),
            r#type: PipelineType::Chat,
            plugins: vec![PluginConfig::SwitchyardRouter {
                models: vec!["mock-small-model".to_string()],
                strategy: None,
                alpha_milli: None,
                witnessed: vec![],
            }],
        }],
    }
}

/// Real end-to-end wire test: real bound TCP listener standing in for the provider, real HTTP
/// client, real router — everything except the far side being the actual internet.
#[tokio::test]
async fn switchyard_router_reaches_a_real_listening_endpoint_and_returns_its_response() {
    let mock_server = MockServer::start().await;

    let mock_completion = json!({
        "id": "wiremock-switchyard-smoke-test",
        "object": "chat.completion",
        "created": 1_700_000_000,
        "model": "mock-small-model",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "real round trip through SwitchyardRouter",
                "name": null,
                "tool_calls": null,
                "tool_call_id": null,
                "refusal": null
            },
            "finish_reason": "stop",
            "logprobs": null
        }],
        "usage": {
            "prompt_tokens": 5,
            "completion_tokens": 6,
            "total_tokens": 11,
            "completion_tokens_details": null,
            "prompt_tokens_details": null
        },
        "system_fingerprint": null
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(mock_completion.clone()))
        .expect(1)
        .mount(&mock_server)
        .await;

    let config = switchyard_config(&mock_server.uri());
    let app_state = Arc::new(AppState::new(config).expect("failed to build AppState"));
    // `hub_lib::routes::create_router` is the real entry point (`main.rs` uses it directly) —
    // it's what actually nests pipeline routers under `/api/v1` and does the
    // `x-traceloop-pipeline` header steering. Calling `AppState::get_current_router` alone (a
    // bare pipeline router with no `/api/v1` prefix) would silently 404 every request in this
    // test, which is exactly what happened the first time this test was written.
    let router = hub_lib::routes::create_router(app_state);
    let server = TestServer::new(router).expect("failed to build TestServer");

    let response = server
        .post("/api/v1/chat/completions")
        .add_header("x-traceloop-pipeline", "switchyard")
        .json(&json!({
            "model": "mock-small-model",
            "messages": [{"role": "user", "content": "hello from the switchyard smoke test"}],
            "temperature": null,
            "top_p": null,
            "n": null,
            "stream": false,
            "stop": null,
            "max_tokens": null,
            "max_completion_tokens": null,
            "parallel_tool_calls": null,
            "presence_penalty": null,
            "frequency_penalty": null,
            "logit_bias": null,
            "tool_choice": null,
            "tools": null,
            "user": null,
            "logprobs": null,
            "top_logprobs": null,
            "response_format": null,
            "reasoning": null,
            "reasoning_effort": null
        }))
        .await;

    response.assert_status_ok();
    let body: serde_json::Value = response.json();
    assert_eq!(body["id"], "wiremock-switchyard-smoke-test");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "real round trip through SwitchyardRouter"
    );

    // Proves the request actually left the process and hit the mock's real listener exactly
    // once — not a short-circuited stub.
    mock_server.verify().await;
}

/// Real live-provider test — deliberately `#[ignore]`d because no real API key is available in
/// the environment this change was made in. Run manually once one is:
///
///   MINIMAX_API_KEY=sk-... cargo test --test switchyard_live_wire_test \
///     switchyard_router_reaches_the_real_minimax_endpoint -- --ignored --nocapture
///
/// This is the honest gap this change leaves open: the plumbing above is proven real, a real
/// authenticated response from `api.minimax.io` (or any other cloud tier) through this exact
/// pipeline is not, because no credential to attempt it existed in this session.
#[tokio::test]
#[ignore = "requires a real MINIMAX_API_KEY; not runnable in this session, see module doc"]
async fn switchyard_router_reaches_the_real_minimax_endpoint() {
    let api_key = std::env::var("MINIMAX_API_KEY")
        .expect("set MINIMAX_API_KEY to run this test — see the #[ignore] reason above");

    let mut provider_params = HashMap::new();
    provider_params.insert(
        "base_url".to_string(),
        "https://api.minimax.io/v1".to_string(),
    );
    let mut model_params = HashMap::new();
    model_params.insert("tier".to_string(), "small".to_string());

    let config = GatewayConfig {
        api_keys: vec![],
        general: None,
        providers: vec![Provider {
            key: "minimax".to_string(),
            r#type: ProviderType::OpenAI,
            api_key,
            params: provider_params,
        }],
        models: vec![ModelConfig {
            key: "minimax-m3".to_string(),
            r#type: "MiniMax-M3".to_string(),
            provider: "minimax".to_string(),
            params: model_params,
        }],
        pipelines: vec![Pipeline {
            name: "switchyard".to_string(),
            r#type: PipelineType::Chat,
            plugins: vec![PluginConfig::SwitchyardRouter {
                models: vec!["minimax-m3".to_string()],
                strategy: None,
                alpha_milli: None,
                witnessed: vec![],
            }],
        }],
    };

    let app_state = Arc::new(AppState::new(config).expect("failed to build AppState"));
    let router = hub_lib::routes::create_router(app_state);
    let server = TestServer::new(router).expect("failed to build TestServer");

    let response = server
        .post("/api/v1/chat/completions")
        .add_header("x-traceloop-pipeline", "switchyard")
        .json(&json!({
            "model": "minimax-m3",
            "messages": [{"role": "user", "content": "Reply with the single word: ok"}],
            "temperature": null, "top_p": null, "n": null, "stream": false, "stop": null,
            "max_tokens": 8, "max_completion_tokens": null, "parallel_tool_calls": null,
            "presence_penalty": null, "frequency_penalty": null, "logit_bias": null,
            "tool_choice": null, "tools": null, "user": null, "logprobs": null,
            "top_logprobs": null, "response_format": null, "reasoning": null,
            "reasoning_effort": null
        }))
        .await;

    response.assert_status_ok();
}
