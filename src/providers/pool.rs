//! `ProviderPool` — relayfold-backed selection across `Arc<dyn Provider>` candidates.
//!
//! Replaces the `HashMap<String, Arc<dyn Provider>>` in `registry.rs` for any caller that
//! wants *selection* (pick-one) rather than *lookup* (get-by-key). The HashMap is kept
//! alongside for callers that genuinely need a name → provider binding (model-config
//! resolution, the `models` route).
//!
//! ## Why relayfold here, not a parallel algorithm
//!
//! `transport::edge_proxy::ConnectorPool` already keys by `PeerId` and routes via
//! `relayfold::Backends` (verified in `transport/src/edge_proxy.rs:31-44`). The AI gateway
//! has the same shape — N candidates, pick one per request, fuse in measured latency after
//! the call. Inventing a second algorithm set for the gateway would be the anti-loop:
//! a known-good primitive, refused, redone differently. The pool reuses `relayfold`'s
//! `Upstream`/`LoadBalance`/`HealthEstimator` exactly.
//!
//! ## Why a parallel `Vec<ProviderAuth>` instead of extending `Upstream`
//!
//! `relayfold::Upstream` is `scheme:host:port` + `weight`. An AI provider is the same
//! host + port plus an API key (and sometimes a region / deployment-id for Azure). Adding
//! `auth: Option<...>` to `Upstream` would change a primitive that's shared with
//! `transport::edge_proxy`'s `ConnectorPool` and `hosting-runtime`'s `proxmox-client`.
//! The pool keeps auth local — a parallel `Vec<Arc<dyn Provider>>` indexed by the same
//! pick index, plus a comment naming this decision.
//!
//! ## Active health probes
//!
//! `pool.spawn_health_probes(...)` (TODO Phase 1.4) will run a 30s-interval HTTP probe
//! per provider, calling `Backends::set_health(idx, healthy)`. Until then, the pool is
//! optimistic: every candidate is `healthy=true` until something flips it.
//!
//! ## RFC 0023 §3.1, Phase 1.3

use std::sync::Arc;

use relayfold::{Backends, HealthEstimator, LoadBalance, Upstream};

use crate::providers::provider::Provider;

fn upstream_from(c: &ProviderCandidate) -> Upstream {
    if c.tls {
        Upstream::https(c.host.clone(), c.port).with_weight(c.weight)
    } else {
        Upstream::http(c.host.clone(), c.port).with_weight(c.weight)
    }
}

/// One pool entry — the relayfold `Upstream` shape for selection, plus the provider
/// itself. `base_url` is what we feed `Upstream::http` / `Upstream::https`; the provider
/// already has the same URL inside its own config, but carrying it here means the pool
/// does not need to know the provider's internal config layout.
pub struct ProviderCandidate {
    /// Provider key as it appears in `config.yaml` (e.g. "openai-prod", "azure-eastus").
    pub key: String,
    /// Display name (e.g. "openai", "anthropic"); what `inject_provider_header` would write.
    pub kind: String,
    /// Coarse weight for `LoadBalance::Weighted`. 1 = equal.
    pub weight: u32,
    /// Host the candidate talks to, derived from `config.params["base_url"]`. The pool
    /// does NOT connect to this directly — that's the provider's job — but `Upstream`
    /// needs a stable identity to pick from, and the host gives it one.
    pub host: String,
    /// Port the candidate talks to. `443` for https, `80` for http.
    pub port: u16,
    /// Whether the candidate is HTTPS (default for OpenAI / Anthropic / Vertex) or HTTP
    /// (rare — local proxies, dev fixtures).
    pub tls: bool,
    /// The actual provider implementation. All chat / completion / embeddings work goes
    /// through here once the pool has picked this candidate.
    pub provider: Arc<dyn Provider>,
}

/// The pool — `Backends<…>` over `ProviderCandidate`s. Cheap to clone (`Backends` carries
/// `Arc`s internally).
pub struct ProviderPool {
    candidates: Vec<ProviderCandidate>,
    backends: Backends,
    health: Vec<Arc<HealthEstimator>>,
}

impl ProviderPool {
    /// Build the pool from a slice of candidates. Order is preserved — `Backends::pick`
    /// returns indices into the same order as `candidates`.
    ///
    /// Active health is initialised to `true` (optimistic). `spawn_health_probes` (TODO
    /// Phase 1.4) will flip them based on actual probes.
    ///
    /// Returns an empty pool (no `Backends` allocation) if `candidates` is empty — callers
    /// should check `is_empty()` before `pick()`.
    pub fn new(candidates: Vec<ProviderCandidate>) -> Self {
        if candidates.is_empty() {
            return ProviderPool {
                candidates,
                backends: Backends::single(Upstream::http("unused.invalid", 0)),
                health: Vec::new(),
            };
        }
        // Build `Backends` by seeding with the first real candidate (`Backends::single`)
        // and `push`ing the rest. This avoids a placeholder Upstream that would either
        // be picked (and look unmatchable in `pick`'s host:port lookup) or shift indices
        // by one. The first candidate lands at index 0 — index parity with `candidates`.
        let mut iter = candidates.iter();
        let first = iter.next().expect("non-empty checked above");
        let first_upstream = upstream_from(first);
        let mut backends = Backends::single(first_upstream);
        for c in iter {
            backends.push(upstream_from(c));
        }

        let health: Vec<Arc<HealthEstimator>> = (0..candidates.len())
            .map(|_| Arc::new(HealthEstimator::new()))
            .collect();

        ProviderPool {
            candidates,
            backends,
            health,
        }
    }

    /// Number of registered candidates.
    #[must_use]
    pub fn len(&self) -> usize {
        self.candidates.len()
    }

    /// Whether the pool is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }

    /// Pick one candidate by `algo`, returning the candidate + its `HealthEstimator` so
    /// the caller can fuse in the measured latency after forwarding.
    ///
    /// `hash_key` only matters for `LoadBalance::Consistent`. Use the model name (or the
    /// request path) for path-affinity; use the tenant id for tenant-affinity.
    #[must_use]
    pub fn pick(
        &self,
        algo: LoadBalance,
        hash_key: &str,
    ) -> Option<(&ProviderCandidate, &Arc<HealthEstimator>)> {
        let (upstream, _estimator_from_backends) = self.backends.pick(algo, hash_key)?;
        // `Backends::pick` returns `(Upstream, &HealthEstimator)`. We want OUR health
        // estimator, indexed into `self.health` by candidate position. Find the
        // matching `host:port` in registration order. Linear scan is fine for the pool
        // sizes we expect (≤ 16 providers per model tier).
        let idx = self
            .candidates
            .iter()
            .position(|c| c.host == upstream.host() && c.port == upstream.port())?;
        Some((&self.candidates[idx], self.health.get(idx)?))
    }

    /// Record a measured round-trip latency in milliseconds for the candidate at `idx`.
    /// Future `LoadBalance::Healthiest` picks will be biased toward lower-latency
    /// candidates as the Kalman-fused estimate moves.
    pub fn record_latency(&self, idx: usize, latency_ms: f64) {
        if let Some(h) = self.health.get(idx) {
            h.observe(latency_ms);
        }
    }

    /// Mark a candidate up or down (e.g. from an active health probe).
    pub fn set_health(&self, idx: usize, healthy: bool) {
        self.backends.set_health(idx, healthy);
    }

    /// All candidates in registration order — for an active health-check loop that needs
    /// to probe every one directly.
    #[must_use]
    pub fn candidates(&self) -> &[ProviderCandidate] {
        &self.candidates
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::provider::Provider;
    use crate::types::ProviderType;
    use async_trait::async_trait;
    use axum::http::StatusCode;

    /// A minimal mock provider for tests. Real provider impls are heavier; the pool only
    /// needs the type to be `Arc<dyn Provider>`.
    struct MockProvider {
        kind: ProviderType,
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn new(_config: &crate::types::Provider) -> Self {
            MockProvider {
                kind: ProviderType::OpenAI,
            }
        }
        fn key(&self) -> String {
            "mock".into()
        }
        fn r#type(&self) -> ProviderType {
            self.kind
        }
        async fn chat_completions(
            &self,
            _payload: crate::models::chat::ChatCompletionRequest,
            _model_config: &crate::types::ModelConfig,
        ) -> Result<crate::models::chat::ChatCompletionResponse, StatusCode> {
            unimplemented!()
        }
        async fn completions(
            &self,
            _payload: crate::models::completion::CompletionRequest,
            _model_config: &crate::types::ModelConfig,
        ) -> Result<crate::models::completion::CompletionResponse, StatusCode> {
            unimplemented!()
        }
        async fn embeddings(
            &self,
            _payload: crate::models::embeddings::EmbeddingsRequest,
            _model_config: &crate::types::ModelConfig,
        ) -> Result<crate::models::embeddings::EmbeddingsResponse, StatusCode> {
            unimplemented!()
        }
    }

    fn candidate(host: &str, port: u16, weight: u32, kind: &str) -> ProviderCandidate {
        ProviderCandidate {
            key: format!("{kind}-key"),
            kind: kind.into(),
            weight,
            host: host.into(),
            port,
            tls: true,
            provider: Arc::new(MockProvider::new(&unimplemented_cfg())),
        }
    }

    // MockProvider::new takes a Provider config; tests don't deref it but the trait
    // `Sized` requirement forces construction through the real deserialised shape. We
    // serialise the bare-minimum valid `Provider` (a `key` is required by serde) and
    // round-trip back through serde. chat_completions/etc. panic if invoked — tests
    // below only call `pick`/`set_health`/`record_latency`.
    fn unimplemented_cfg() -> crate::types::Provider {
        serde_json::from_str(r#"{"key":"mock","type":"openai"}"#).expect("valid provider config")
    }

    #[test]
    fn round_robin_visits_each_candidate() {
        let pool = ProviderPool::new(vec![
            candidate("api.openai.com", 443, 1, "openai"),
            candidate("api.anthropic.com", 443, 1, "anthropic"),
            candidate(
                "bedrock-runtime.us-east-1.amazonaws.com",
                443,
                1,
                "the ops stack",
            ),
        ]);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..6 {
            let (c, _) = pool
                .pick(LoadBalance::RoundRobin, "")
                .expect("pool non-empty");
            seen.insert(c.kind.clone());
        }
        assert_eq!(seen.len(), 3);
    }

    #[test]
    fn weighted_picks_higher_weight_candidate_more() {
        // 9:1 weighted — over 100 picks, the high-weight candidate should land ~90 times.
        let pool = ProviderPool::new(vec![
            candidate("heavy.example", 443, 9, "heavy"),
            candidate("light.example", 443, 1, "light"),
        ]);
        let mut heavy = 0;
        for i in 0..100 {
            let (c, _) = pool.pick(LoadBalance::Weighted, &format!("k{i}")).unwrap();
            if c.kind == "heavy" {
                heavy += 1;
            }
        }
        // Loose bound — splitmix64 is fine but exact counts vary.
        assert!(heavy > 70, "heavy should win ≥70/100 picks, got {heavy}");
    }

    #[test]
    fn consistent_picks_same_key_to_same_candidate() {
        let pool = ProviderPool::new(vec![
            candidate("a.example", 443, 1, "a"),
            candidate("b.example", 443, 1, "b"),
        ]);
        let first = pool
            .pick(LoadBalance::Consistent, "tenant-7")
            .unwrap()
            .0
            .kind
            .clone();
        for _ in 0..10 {
            let (c, _) = pool.pick(LoadBalance::Consistent, "tenant-7").unwrap();
            assert_eq!(c.kind, first, "same hash_key must land same candidate");
        }
    }

    #[test]
    fn set_health_down_steers_picks_away() {
        let pool = ProviderPool::new(vec![
            candidate("a.example", 443, 1, "a"),
            candidate("b.example", 443, 1, "b"),
        ]);
        pool.set_health(0, false);
        for _ in 0..10 {
            let (c, _) = pool.pick(LoadBalance::RoundRobin, "").unwrap();
            assert_eq!(c.kind, "b", "only b is healthy");
        }
    }

    #[test]
    fn record_latency_does_not_panic_on_unknown_index() {
        let pool = ProviderPool::new(vec![candidate("a.example", 443, 1, "a")]);
        // Out-of-range index must be a no-op, not a panic.
        pool.record_latency(99, 42.0);
    }
}
