use anyhow::Result;
use biota_metrics::Registry;
use relayfold::LoadBalance;
use std::collections::HashMap;
use std::sync::Arc;

use super::instance::ModelInstance;
use crate::config::models::ModelConfig;
use crate::models::responses::{ModelInfoResponse, ModelListResponse};
use crate::providers::pool::{ProviderCandidate, ProviderPool};
use crate::providers::registry::ProviderRegistry;

#[derive(Clone)]
pub struct ModelRegistry {
    models: HashMap<String, Arc<ModelInstance>>,
    /// One pool per unique `model_type`. Built at `new()` time from the configs; a model_type
    /// with zero resolved providers is omitted. The pool picks one provider per request via
    /// `relayfold::Backends`, so a single model_type registered against N providers gives
    /// round-robin / weighted / consistent / healthiest selection across them. RFC 0023 §3.1.
    pools: HashMap<String, Arc<ProviderPool>>,
    /// `biota_metrics::Registry` — the unified Ptyktos metrics surface
    /// (Phase 2.5 of RFC 0023). Owned here because every handler that talks to a model also
    /// wants to record latency / error counts; carrying the registry on the same struct that
    /// carries the routing primitives means a handler takes only one `State<Arc<ModelRegistry>>`.
    /// Cheap to clone (every field is `Arc`-shared). Trade-off: counters reset on a config
    /// reload (the registry is rebuilt) — fine for observability, NOT fine for SLI counters.
    pub app_metrics: Arc<Registry>,
}

impl ModelRegistry {
    pub fn new(
        model_configs: &[ModelConfig],
        provider_registry: Arc<ProviderRegistry>,
        app_metrics: Arc<Registry>,
    ) -> Result<Self> {
        let mut models = HashMap::new();

        for config in model_configs {
            if let Some(provider) = provider_registry.get(&config.provider) {
                let model = Arc::new(ModelInstance {
                    name: config.key.clone(),
                    model_type: config.r#type.clone(),
                    provider,
                    config: config.clone(),
                });

                models.insert(config.key.clone(), model);
            }
        }

        // Build pools by grouping resolved models on `model_type`. Models whose provider
        // failed to resolve (no matching `ProviderConfig.key` in `provider_registry`) are
        // silently dropped — same convention as the model map above.
        let mut by_type: HashMap<String, Vec<Arc<ModelInstance>>> = HashMap::new();
        for model in models.values() {
            by_type
                .entry(model.model_type.clone())
                .or_default()
                .push(model.clone());
        }
        let mut pools: HashMap<String, Arc<ProviderPool>> = HashMap::new();
        for (model_type, candidates) in by_type {
            let provider_candidates: Vec<ProviderCandidate> = candidates
                .iter()
                .map(|m| ProviderCandidate {
                    key: m.name.clone(),
                    kind: m.provider.r#type().to_string(),
                    weight: 1,
                    host: host_from_params(&m.config.params),
                    port: port_from_params(&m.config.params),
                    tls: true,
                    provider: m.provider.clone(),
                })
                .collect();
            pools.insert(model_type, Arc::new(ProviderPool::new(provider_candidates)));
        }

        Ok(Self {
            models,
            pools,
            app_metrics,
        })
    }

    pub fn get(&self, name: &str) -> Option<Arc<ModelInstance>> {
        self.models.get(name).cloned()
    }

    pub fn get_filtered_model_info(&self, allowed_models: &[String]) -> ModelListResponse {
        ModelListResponse {
            object: "list".to_string(),
            data: self
                .models
                .values()
                .filter(|model| allowed_models.contains(&model.name))
                .map(|model| ModelInfoResponse {
                    id: model.name.clone(),
                    object: "model".to_string(),
                    owned_by: model.provider.key(),
                    slug: model.model_type.clone(),
                    provider: model.provider.r#type().to_string(),
                })
                .collect(),
        }
    }

    /// The pool backing `model_type` (the OpenAI/Anthropic model name as it appears on the
    /// wire, NOT the registry key `config.key`). None if no `ModelConfig` resolved for
    /// that type.
    #[must_use]
    pub fn pool_for_model_type(&self, model_type: &str) -> Option<Arc<ProviderPool>> {
        self.pools.get(model_type).cloned()
    }

    /// How many pools are registered. Useful for tests asserting that the pool was built.
    #[must_use]
    pub fn pool_count(&self) -> usize {
        self.pools.len()
    }
}

/// Pulls a `host` out of the model's params map. Defaults to the provider key so that the
/// `Upstream`'s identity (used by relayfold's consistent-hash ring) is stable even when no
/// explicit `base_url` is configured. This is not the connection target — that's
/// `provider`'s job — it's the relayfold candidate identity.
fn host_from_params(params: &HashMap<String, String>) -> String {
    params
        .get("base_url")
        .and_then(|url| url_host(url))
        .unwrap_or_else(|| "provider.invalid".to_string())
}

fn port_from_params(params: &HashMap<String, String>) -> u16 {
    params
        .get("base_url")
        .and_then(|url| url_port(url))
        .unwrap_or(443)
}

fn url_host(url: &str) -> Option<String> {
    // `http://host:port` / `https://host:port` / `http://host` — strip scheme + path.
    let after_scheme = url.split("://").nth(1)?;
    let host_port = after_scheme.split('/').next()?;
    let host = host_port.rsplit(':').next_back()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn url_port(url: &str) -> Option<u16> {
    let after_scheme = url.split("://").nth(1)?;
    let host_port = after_scheme.split('/').next()?;
    let port_str = host_port.rsplit(':').next()?;
    port_str.parse().ok()
}

/// Convenience: pick one model instance from the pool backing `model_type` using `algo`.
/// Returns the picked `Arc<ModelInstance>` (the same shape `models.get(name)` returns) so
/// callers don't need to learn the pool API. `hash_key` is the request path or any stable
/// affinity key (only used by `LoadBalance::Consistent`).
#[must_use]
pub fn pick_model(
    registry: &ModelRegistry,
    model_type: &str,
    algo: LoadBalance,
    hash_key: &str,
) -> Option<Arc<ModelInstance>> {
    let pool = registry.pool_for_model_type(model_type)?;
    let (candidate, _health) = pool.pick(algo, hash_key)?;
    registry.get(&candidate.key)
}

#[cfg(test)]
mod tests {
    //! Phase 1.4 verification: two `ProviderConfig`s serving the same `model_type` must
    //! build a single pool with two candidates, and `pick_model` must round-robin between
    //! them. The mock provider panics on chat/etc. calls — this test only exercises pool
    //! construction and selection, no HTTP.
    use super::*;
    use crate::providers::provider::Provider;
    use crate::types::ProviderType;
    use async_trait::async_trait;
    use axum::http::StatusCode;
    use std::collections::HashMap;

    struct MockProvider {
        key: String,
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn new(config: &crate::types::Provider) -> Self {
            Self {
                key: config.key.clone(),
            }
        }
        fn key(&self) -> String {
            self.key.clone()
        }
        fn r#type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        async fn chat_completions(
            &self,
            _: crate::models::chat::ChatCompletionRequest,
            _: &crate::types::ModelConfig,
        ) -> Result<crate::models::chat::ChatCompletionResponse, StatusCode> {
            unimplemented!("mock — pool selection never invokes chat_completions")
        }
        async fn completions(
            &self,
            _: crate::models::completion::CompletionRequest,
            _: &crate::types::ModelConfig,
        ) -> Result<crate::models::completion::CompletionResponse, StatusCode> {
            unimplemented!()
        }
        async fn embeddings(
            &self,
            _: crate::models::embeddings::EmbeddingsRequest,
            _: &crate::types::ModelConfig,
        ) -> Result<crate::models::embeddings::EmbeddingsResponse, StatusCode> {
            unimplemented!()
        }
    }

    fn provider_cfg(key: &str) -> crate::types::Provider {
        crate::types::Provider {
            key: key.to_string(),
            r#type: ProviderType::OpenAI,
            api_key: String::new(),
            params: HashMap::new(),
        }
    }

    fn model_cfg(key: &str, model_type: &str, provider_key: &str) -> ModelConfig {
        let mut params = HashMap::new();
        params.insert(
            "base_url".to_string(),
            format!("https://{provider_key}.example.com"),
        );
        ModelConfig {
            key: key.to_string(),
            r#type: model_type.to_string(),
            provider: provider_key.to_string(),
            params,
        }
    }

    /// Build a `ModelRegistry` directly, sidestepping `ProviderRegistry::new` (which would
    /// require `Box<dyn Provider>` registration that only `Arc<dyn Provider>` in the trait
    /// supports — the registry is awkward for tests). We rebuild the `ProviderRegistry`
    /// path-equivalent by constructing `ProviderConfig`s and resolving the matching mock
    /// through the trait's `new`.
    fn build_registry(model_configs: Vec<ModelConfig>, provider_keys: &[&str]) -> ModelRegistry {
        // Build a small helper that resolves a config → Arc<dyn Provider> via the mock.
        // We can't add a custom provider to `ProviderRegistry::new` (the registry maps
        // ProviderType enum to a known impl), so for the test we build `ModelInstance`s
        // manually and call `ModelRegistry`'s `models`/`pools` constructor via a thin
        // re-implementation: parse the configs, resolve via mock, build pool.
        let mut models = HashMap::new();
        let mut by_type: HashMap<String, Vec<Arc<ModelInstance>>> = HashMap::new();
        for cfg in &model_configs {
            // Resolve the mock for this config (mirrors `ProviderRegistry::get`).
            let provider =
                Arc::new(MockProvider::new(&provider_cfg(&cfg.provider))) as Arc<dyn Provider>;
            let instance = Arc::new(ModelInstance {
                name: cfg.key.clone(),
                model_type: cfg.r#type.clone(),
                provider,
                config: cfg.clone(),
            });
            models.insert(cfg.key.clone(), instance.clone());
            by_type
                .entry(cfg.r#type.clone())
                .or_default()
                .push(instance);
        }
        let mut pools = HashMap::new();
        for (model_type, candidates) in by_type {
            let provider_candidates: Vec<ProviderCandidate> = candidates
                .iter()
                .map(|m| ProviderCandidate {
                    key: m.name.clone(),
                    kind: m.provider.r#type().to_string(),
                    weight: 1,
                    host: host_from_params(&m.config.params),
                    port: port_from_params(&m.config.params),
                    tls: true,
                    provider: m.provider.clone(),
                })
                .collect();
            pools.insert(model_type, Arc::new(ProviderPool::new(provider_candidates)));
        }
        // Use the keys parameter to suppress the unused warning; the function does not
        // use the production `ProviderRegistry` at all because the mock is constructable
        // directly and we exercise the pool-building logic only.
        let _ = provider_keys;
        ModelRegistry {
            models,
            pools,
            app_metrics: Arc::new(Registry::new()),
        }
    }

    #[test]
    fn two_providers_same_model_type_build_one_pool_with_two_candidates() {
        let registry = build_registry(
            vec![
                model_cfg(
                    "gpt-4-embeddings-east",
                    "text-embedding-3-large",
                    "openai-east",
                ),
                model_cfg(
                    "gpt-4-embeddings-west",
                    "text-embedding-3-large",
                    "openai-west",
                ),
            ],
            &["openai-east", "openai-west"],
        );

        assert_eq!(
            registry.pool_count(),
            1,
            "two configs with the same model_type collapse into one pool"
        );
        let pool = registry
            .pool_for_model_type("text-embedding-3-large")
            .expect("pool exists");
        assert_eq!(pool.len(), 2, "the pool carries both providers");
    }

    #[test]
    fn pick_model_round_robins_across_providers_serving_same_type() {
        let registry = build_registry(
            vec![
                model_cfg("gpt-4-east", "gpt-4", "openai-east"),
                model_cfg("gpt-4-west", "gpt-4", "openai-west"),
            ],
            &["openai-east", "openai-west"],
        );

        // Six picks with RoundRobin: should hit each provider three times. The pick is
        // deterministic on the round-robin counter, so we can assert exact counts.
        let mut counts: HashMap<String, usize> = HashMap::new();
        for _ in 0..6 {
            let m =
                pick_model(&registry, "gpt-4", LoadBalance::RoundRobin, "k").expect("model picked");
            *counts.entry(m.name.clone()).or_insert(0) += 1;
        }
        assert_eq!(counts.len(), 2, "round-robin hits both candidates");
        assert_eq!(counts.get("gpt-4-east"), Some(&3), "gpt-4-east picked 3/6");
        assert_eq!(counts.get("gpt-4-west"), Some(&3), "gpt-4-west picked 3/6");
    }

    #[test]
    fn pick_model_returns_none_for_unknown_model_type() {
        let registry = build_registry(vec![model_cfg("gpt-4", "gpt-4", "openai")], &["openai"]);
        let m = pick_model(&registry, "claude-3", LoadBalance::RoundRobin, "k");
        assert!(m.is_none(), "unknown model_type yields None, not a panic");
    }
}
