use serde::{Deserialize, Serialize};
// use serde_json::Value as JsonValue; // Removed
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use utoipa::ToSchema;

fn default_trace_content_enabled() -> bool {
    true
}

fn no_api_key() -> String {
    "".to_string()
}

fn default_log_level_core() -> String {
    "warning".to_string()
}

fn default_cost_currency() -> String {
    "USD".to_string()
}

/// The default bound on a request body the spend meter will buffer (only for an opt-in
/// content id). 16 MiB: a chat request is far below it, and an upload never is held unbounded.
fn default_spend_max_body_bytes() -> usize {
    16 * 1024 * 1024
}

/// Enum representing the type of LLM provider.
#[derive(Serialize, Deserialize, Debug, ToSchema, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ProviderType {
    #[serde(rename = "azure")]
    Azure,
    #[serde(rename = "openai")]
    OpenAI,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "the ops stack")]
    Bedrock,
    #[serde(rename = "vertexai")]
    VertexAI,
    /// A decision arm distilled by `autofold`, served on the same route as a model.
    #[serde(rename = "decider")]
    Decider,
}

impl std::fmt::Display for ProviderType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderType::Azure => write!(f, "azure"),
            ProviderType::OpenAI => write!(f, "openai"),
            ProviderType::Anthropic => write!(f, "anthropic"),
            ProviderType::Bedrock => write!(f, "the ops stack"),
            ProviderType::VertexAI => write!(f, "vertexai"),
            ProviderType::Decider => write!(f, "decider"),
        }
    }
}

impl std::str::FromStr for ProviderType {
    type Err = String; // Or a custom error type

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "azure" => Ok(ProviderType::Azure),
            "openai" => Ok(ProviderType::OpenAI),
            "anthropic" => Ok(ProviderType::Anthropic),
            "the ops stack" => Ok(ProviderType::Bedrock),
            "vertexai" => Ok(ProviderType::VertexAI),
            "decider" => Ok(ProviderType::Decider),
            _ => Err(format!("Unknown provider type: {s}")),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Provider {
    pub key: String,
    pub r#type: ProviderType,

    #[serde(default = "no_api_key")]
    pub api_key: String,

    #[serde(flatten, default, skip_serializing_if = "HashMap::is_empty")]
    pub params: HashMap<String, String>,
}

impl Hash for Provider {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
        self.r#type.hash(state);
        self.api_key.hash(state);
        // Hash the params by sorting keys and hashing key-value pairs
        let mut params_vec: Vec<_> = self.params.iter().collect();
        params_vec.sort_by_key(|(k, _)| *k);
        for (k, v) in params_vec {
            k.hash(state);
            v.hash(state);
        }
    }
}

// Renamed from SharedModelConfig
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ModelConfig {
    pub key: String,
    pub r#type: String,   // Actual model name, e.g., "gpt-4o"
    pub provider: String, // Key of the Provider struct

    #[serde(flatten, default, skip_serializing_if = "HashMap::is_empty")]
    pub params: HashMap<String, String>,
    // ee_id: Option<Uuid>, // Removed
    // enabled: bool, // Removed
}

impl Hash for ModelConfig {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
        self.r#type.hash(state);
        self.provider.hash(state);
        // Hash the params by sorting keys and hashing key-value pairs
        let mut params_vec: Vec<_> = self.params.iter().collect();
        params_vec.sort_by_key(|(k, _)| *k);
        for (k, v) in params_vec {
            k.hash(state);
            v.hash(state);
        }
    }
}

// Renamed from SharedPipelineType (name is identical to original in src)
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum PipelineType {
    Chat,
    Completion,
    Embeddings,
}

// Renamed from SharedPipelinePluginConfig (name is identical to original in src)
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum PluginConfig {
    Logging {
        #[serde(default = "default_log_level_core")] // Renamed default fn to avoid conflict
        level: String,
    },
    Tracing {
        endpoint: String,
        api_key: String,
    },
    ModelRouter {
        models: Vec<String>,
    },
    /// Tier-based routing: pick the cheapest eligible model for the request, escalating on
    /// capability mismatch or (once calibrated) an out-of-distribution guard trip, refusing
    /// rather than truncating or guessing. `models` names `ModelConfig` keys already registered
    /// under this gateway's `models:` list — the model's own `params` supply the extra
    /// per-endpoint metadata this plugin needs (`tier`: `small`|`medium`|`frontier`, `context`:
    /// max prompt+reply tokens as a string, `supports_tools`: `"true"`|`"false"`, `role`:
    /// `research`|`development`|`any`, all optional — see `pipelines::switchyard` for defaults).
    /// Chat pipelines only for now — a `Completion`/`Embeddings` pipeline configured with this
    /// plugin registers no route (404s loud rather than silently misrouting).
    SwitchyardRouter {
        models: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strategy: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alpha_milli: Option<u32>,
        /// Witness texts to calibrate the admission guard from. Without any, every request
        /// escalates to the most capable eligible endpoint — silence is not assent.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        witnessed: Vec<String>,
    },
    /// Real Cedar + GoRules ZEN policy/spend gate via `telos-client`, applied to every route in
    /// the pipeline (not just one plugin's routes). `margin_repo_root` selects margin's own real
    /// ruleset (`policies/cedar/margin.cedar` + its ZEN spend bands) — omit it to use Telos's
    /// bundled permit-by-default rulesets instead. `max_cost_usd_per_request` is a real,
    /// operator-set worst-case ceiling checked against `purpose`'s ZEN spend band; ai-gateway
    /// doesn't compute a per-token cost yet, so this must be configured, not guessed.
    TelosGate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        margin_repo_root: Option<String>,
        purpose: String,
        max_cost_usd_per_request: String,
        tenant_id: String,
    },
    /// Federate MCP tool servers (local stdio processes) into one catalog, reachable via
    /// `GET /tools` (list) and `POST /tools/call` (dispatch). Ported from conduit's
    /// `federation`/`client` modules — see `pipelines::tools` for the mechanics. Upstreams spawn
    /// lazily on first request, not at pipeline-build time.
    ToolFederation {
        servers: Vec<ToolServerConfig>,
    },
    /// REMOVED. Context compression is not a gateway pipeline. The variant exists only so a configuration that still lists
    /// `headroom-compress` keeps parsing; it does nothing and logs a warning when the pipeline is built. Delete it from
    /// the configuration; this variant goes away in a later release.
    HeadroomCompress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_budget: Option<usize>,
    },
    /// Strip comments/boilerplate from the last message's text via `rtk`'s ported filter
    /// engine (github.com/rtk-ai/rtk) — `level` is `"none"|"minimal"|"aggressive"`, `language`
    /// is a file-extension-shaped hint (`"rs"`, `"py"`, `"json"`, …) since no filename exists
    /// on a raw chat request; omit for `Language::Unknown`. See `pipelines::rtk_filter`.
    RtkFilter {
        level: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    /// Per-pipeline spend observability (TCO modeling) via the ported `loop_::quota` kernel
    /// (syndesi's proven "spend exactly once" state machine) — records real token usage per
    /// non-streaming response, exposed at `GET /spend`. `cost_cents_per_1k_tokens` is real,
    /// operator-configured pricing, not a fabricated estimate — see `pipelines::spend_ledger`.
    SpendLedger {
        limit_cents: u64,
        cost_cents_per_1k_tokens: u64,
        #[serde(default = "default_cost_currency")]
        currency: String,
        /// Per-tenant ceilings; a tenant absent here uses `limit_cents`. `limit_cents: 0` is a
        /// fail-closed default (no request may spend), not "unlimited".
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        tenant_limits: std::collections::BTreeMap<String, u64>,
        /// Budget window in seconds; spend resets when it rolls over. `0` (the default) never
        /// resets.
        #[serde(default)]
        window_seconds: u64,
        /// LOCAL DEVELOPMENT ONLY: admit requests that carry no tenant at all. It never
        /// bypasses a counted tenant's ceiling; leave it off in any deployment with auth.
        #[serde(default)]
        open_mode: bool,
        /// The largest request body the meter buffers, and only when the caller opted into
        /// content dedupe (`x-request-id-content: true` with no `x-request-id`).
        #[serde(default = "default_spend_max_body_bytes")]
        max_body_bytes: usize,
    },
}

/// One MCP tool server to federate. `BTreeMap`, not `HashMap`, for `environment` — this struct
/// sits inside `PluginConfig`, which derives `Hash`, and `HashMap` isn't.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ToolServerConfig {
    pub name: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub environment: std::collections::BTreeMap<String, String>,
    #[serde(default = "default_tool_server_enabled")]
    pub enabled: bool,
}

fn default_tool_server_enabled() -> bool {
    true
}

// Renamed from SharedPipelineConfig
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Hash)]
pub struct Pipeline {
    pub name: String,
    pub r#type: PipelineType,

    // #[serde(with = "serde_yaml::with::singleton_map_recursive")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<PluginConfig>,
    // ee_id: Option<Uuid>, // Removed
    // enabled: bool, // Removed
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Hash)]
pub struct General {
    #[serde(default = "default_trace_content_enabled")]
    pub trace_content_enabled: bool,
}

// GatewayConfig name remains the same
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Hash)]
pub struct GatewayConfig {
    pub general: Option<General>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<Provider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipelines: Vec<Pipeline>,
    /// Phase 2.1 of RFC 0023 — API keys for incoming-request auth. Each entry is
    /// `(tenant_id, key_digest_hex, allowed_models?)` where `key_digest_hex` is
    /// `HMAC-SHA256(server_secret, raw_key)` (the operator computes the digest out-of-band
    /// and pastes only the hex). The raw key is never persisted anywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_keys: Vec<crate::auth::ApiKeyEntry>,
}

#[cfg(test)]
mod legacy_plugin_tests {
    use super::PluginConfig;

    #[test]
    fn a_config_that_still_lists_headroom_compress_keeps_parsing() {
        let p: PluginConfig =
            serde_json::from_str(r#"{"type":"headroom-compress","token_budget":4000}"#)
                .or_else(|_| serde_json::from_str(r#"{"headroom-compress":{"token_budget":4000}}"#))
                .expect(
                    "the removed plugin must still deserialize so existing configs do not break",
                );
        assert!(matches!(
            p,
            PluginConfig::HeadroomCompress {
                token_budget: Some(4000)
            }
        ));
    }
}
