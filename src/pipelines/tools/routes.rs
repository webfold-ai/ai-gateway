//! HTTP surface over `federation`: `GET /tools` (list the federated catalog) and
//! `POST /tools/call` (dispatch). New to ai-gateway — conduit's own module has no HTTP layer of
//! its own, this is the wiring that makes it reachable as a gateway route.

use super::federation::{
    build_catalog, call_federated, CatalogEntry, McpConfig, McpLocalConfig, Upstream,
};
use crate::types::ToolServerConfig;
use axum::{
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use hashtrinity::Table;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{Mutex, OnceCell};

struct FederationState {
    upstreams: Vec<Upstream>,
    catalog: Vec<CatalogEntry>,
}

#[derive(Clone)]
struct ToolsState {
    servers: Arc<Vec<ToolServerConfig>>,
    federation: Arc<OnceCell<Mutex<FederationState>>>,
}

/// Spawns upstream MCP servers on the first request, not at router-build time — building the
/// pipeline router is synchronous, spawning subprocesses and listing their tools is not.
async fn ensure_federated(state: &ToolsState) -> &Mutex<FederationState> {
    state
        .federation
        .get_or_init(|| async {
            let mut table: Table<String, McpConfig> = Table::new();
            for server in state.servers.iter() {
                let mut env: Table<String, String> = Table::new();
                for (key, value) in &server.environment {
                    env.insert(key.clone(), value.clone());
                }
                table.insert(
                    server.name.clone(),
                    McpConfig::Local(McpLocalConfig {
                        command: server.command.clone(),
                        cwd: server.cwd.clone(),
                        environment: env,
                        enabled: server.enabled,
                        timeout: None,
                    }),
                );
            }
            let (mut upstreams, skipped) = super::federation::spawn_upstreams(&table).await;
            for reason in &skipped {
                tracing::warn!("tool federation: {reason}");
            }
            let catalog = build_catalog(&mut upstreams).await;
            Mutex::new(FederationState { upstreams, catalog })
        })
        .await
}

#[derive(Serialize)]
struct ToolInfo {
    name: String,
    description: String,
    input_schema: Value,
}

async fn list_tools(State(state): State<ToolsState>) -> impl IntoResponse {
    let lock = ensure_federated(&state).await;
    let guard = lock.lock().await;
    let tools: Vec<ToolInfo> = guard
        .catalog
        .iter()
        .map(|entry| ToolInfo {
            name: entry.prefixed_name.clone(),
            description: entry.tool.description.clone(),
            input_schema: entry.tool.input_schema.clone(),
        })
        .collect();
    Json(tools)
}

#[derive(Deserialize)]
struct ToolCallRequest {
    name: String,
    #[serde(default = "default_arguments")]
    arguments: Value,
}

fn default_arguments() -> Value {
    serde_json::json!({})
}

async fn call_tool(
    State(state): State<ToolsState>,
    Json(payload): Json<ToolCallRequest>,
) -> impl IntoResponse {
    let lock = ensure_federated(&state).await;
    let mut guard = lock.lock().await;
    let FederationState { upstreams, catalog } = &mut *guard;
    match call_federated(catalog, upstreams, &payload.name, payload.arguments).await {
        Some(Ok(text)) => (StatusCode::OK, text).into_response(),
        Some(Err(error)) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            format!("no federated tool named `{}`", payload.name),
        )
            .into_response(),
    }
}

/// `/tools` + `/tools/call`, state-complete (`Router<()>`) — mount into a pipeline router
/// carrying a different state type via `nest_service`, not `.merge` (axum 0.8 has no
/// `From<Router<()>>` blanket for a differently-stated parent).
pub fn tool_routes(servers: Vec<ToolServerConfig>) -> Router {
    let state = ToolsState {
        servers: Arc::new(servers),
        federation: Arc::new(OnceCell::new()),
    };
    Router::new()
        .route("/tools", get(list_tools))
        .route("/tools/call", post(call_tool))
        .with_state(state)
}
