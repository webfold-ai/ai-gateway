//! `biota_metrics::Registry` — the unified Ptyktos metrics surface.
//!
//! Phase 2.5 of RFC 0023. Centralises the metric NAMES + bound choices so every handler
//! that records to the registry uses the same histogram (a per-provider latency bucket
//! layout). The provider is a `provider` label, not part of the metric name: a provider key such as
//! `openai-east` is not a legal Prometheus name, and one illegal name fails the whole scrape.
//!
//! The registry itself is owned by [`crate::state::AppState`] — cheap to clone (every
//! field is `Arc`-shared), so this module never owns a registry, only records into
//! one passed in. Tests can construct a fresh `Registry` and exercise the recording
//! paths directly.

use std::sync::Arc;
use std::time::Duration;

use biota_metrics::Registry;

/// Standard HTTP-latency bucket layout, in seconds. Matches the fleet-daemon scrape
/// config's expectations so a single PromQL query can span both surfaces.
///
/// `0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0` — the same bucket set
/// `axum-prometheus` ships by default, so per-handler latency from this stack and the
/// the ops stack Registry histograms can be aggregated on the same histogram in Grafana.
const LATENCY_BUCKETS_SECONDS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Metric name for per-provider upstream latency. Histogram, seconds.
const PROVIDER_LATENCY_METRIC: &str = "ptyktos_provider_request_duration_seconds";

/// Metric name for per-provider request count (success + error combined). Counter.
const PROVIDER_REQUESTS_METRIC: &str = "ptyktos_provider_requests_total";

/// Metric name for per-provider error count. Counter.
const PROVIDER_ERRORS_METRIC: &str = "ptyktos_provider_errors_total";

/// Metric name for a decider arm's witness count from `DeciderProvider::trained()`. Gauge.
const DECIDER_WITNESSES_METRIC: &str = "ptyktos_decider_witnesses";

/// Metric name for whether a decider arm has holdout accuracy (`1` if trained, `0` if not). Gauge.
const DECIDER_TRAINED_METRIC: &str = "ptyktos_decider_trained";

/// Metric name for a decider arm's holdout accuracy (`0.0..=1.0`), when trained. Gauge.
const DECIDER_HOLDOUT_ACCURACY_METRIC: &str = "ptyktos_decider_holdout_accuracy";

/// Metric name for cents spent by the gateway, per tenant / lane / served model / streamed.
/// Counter. Item 687's spend meter is what increments it.
const SPEND_CENTS_METRIC: &str = "ptyktos_gateway_spend_cents_total";

/// Metric name for tokens metered, split by `kind` (prompt / completion). Counter.
const TOKENS_METRIC: &str = "ptyktos_gateway_tokens_total";

/// Metric name for budget refusals (the typed 429 / mid-stream cut). Counter.
const BUDGET_REFUSALS_METRIC: &str = "ptyktos_gateway_budget_refusals_total";

/// Metric name for appended usage events (the record's own count). Counter.
const USAGE_EVENTS_METRIC: &str = "ptyktos_gateway_usage_events_total";

/// Metric name for the live mid-stream estimate the guard reads. Gauge - a projection, never
/// a ledger, and labelled `estimated` in the design doc.
const ESTIMATE_CENTS_METRIC: &str = "ptyktos_gateway_spend_estimate_cents";

/// Metric name for the events that could not be delivered to the record layer. Counter.
const USAGE_DELIVERY_FAILURES_METRIC: &str = "ptyktos_gateway_usage_delivery_failures_total";

/// Metric name for the events the bounded outbox had to drop. Counter - never silent.
const USAGE_SPILLED_METRIC: &str = "ptyktos_gateway_usage_events_spilled_total";

/// Metric name for the events waiting in the outbox for a retry. Gauge.
const USAGE_OUTBOX_METRIC: &str = "ptyktos_gateway_usage_outbox_pending";

/// Increment a labelled counter `n` times. The counter surface this crate already uses is
/// `inc()`; a token count is small enough that the loop is cheaper than a second dependency
/// assumption about biota's API.
fn add_counter(registry: &Arc<Registry>, name: &str, labels: &[(&str, &str)], n: u64) {
    // Re-fetch the counter per increment: it keeps this correct whether biota's `inc` takes
    // `&self` or `&mut self` (a temporary is mutable either way) without assuming its API.
    for _ in 0..n {
        registry.counter_with(name, labels).inc();
    }
}

/// Record metered tokens for one tenant / lane / served model. `streamed` distinguishes the
/// SSE path from the buffered one so the two can be summed or compared in PromQL.
pub fn record_tokens(
    registry: &Arc<Registry>,
    tenant: &str,
    lane: Option<&str>,
    served: &str,
    prompt_tokens: u32,
    completion_tokens: u32,
    streamed: bool,
) {
    let lane = lane.unwrap_or("");
    let streamed = if streamed { "true" } else { "false" };
    add_counter(
        registry,
        TOKENS_METRIC,
        &[
            ("tenant", tenant),
            ("lane", lane),
            ("model", served),
            ("streamed", streamed),
            ("kind", "prompt"),
        ],
        u64::from(prompt_tokens),
    );
    add_counter(
        registry,
        TOKENS_METRIC,
        &[
            ("tenant", tenant),
            ("lane", lane),
            ("model", served),
            ("streamed", streamed),
            ("kind", "completion"),
        ],
        u64::from(completion_tokens),
    );
}

/// Record cents spent for one tenant / lane / served model.
pub fn record_spend_cents(
    registry: &Arc<Registry>,
    tenant: &str,
    lane: Option<&str>,
    served: &str,
    cost_cents: u64,
    streamed: bool,
) {
    let streamed = if streamed { "true" } else { "false" };
    add_counter(
        registry,
        SPEND_CENTS_METRIC,
        &[
            ("tenant", tenant),
            ("lane", lane.unwrap_or("")),
            ("model", served),
            ("streamed", streamed),
        ],
        cost_cents,
    );
}

/// Record one refused request (the gate's 429 or the mid-stream cut).
pub fn record_budget_refusal(
    registry: &Arc<Registry>,
    tenant: &str,
    lane: Option<&str>,
    served: &str,
) {
    add_counter(
        registry,
        BUDGET_REFUSALS_METRIC,
        &[
            ("tenant", tenant),
            ("lane", lane.unwrap_or("")),
            ("model", served),
        ],
        1,
    );
}

/// Record one appended usage event: the event count (labelled by whether its cost is an
/// estimate) and the estimate cents the guard projected while it was in flight.
pub fn record_usage_event(
    registry: &Arc<Registry>,
    tenant: &str,
    lane: Option<&str>,
    served: &str,
    cost_cents: u64,
    estimated: bool,
    streamed: bool,
) {
    let estimated = if estimated { "true" } else { "false" };
    let streamed = if streamed { "true" } else { "false" };
    add_counter(
        registry,
        USAGE_EVENTS_METRIC,
        &[
            ("tenant", tenant),
            ("lane", lane.unwrap_or("")),
            ("model", served),
            ("estimated", estimated),
        ],
        1,
    );
    add_counter(
        registry,
        SPEND_CENTS_METRIC,
        &[
            ("tenant", tenant),
            ("lane", lane.unwrap_or("")),
            ("model", served),
            ("streamed", streamed),
            ("estimated", estimated),
        ],
        cost_cents,
    );
}

/// Record the labelled estimate the guard reads mid-stream. Never the ledger.
pub fn record_estimate_cents(
    registry: &Arc<Registry>,
    tenant: &str,
    lane: Option<&str>,
    served: &str,
    estimate_cents: u64,
) {
    registry
        .gauge_with(
            ESTIMATE_CENTS_METRIC,
            &[
                ("tenant", tenant),
                ("lane", lane.unwrap_or("")),
                ("model", served),
            ],
        )
        .set(estimate_cents as f64);
}

/// Record the delivery state after one appended event: a FAILED DELIVERY is a counter, a spill
/// is a counter, and the outbox depth is a gauge, so a lost delivery is visible rather than a
/// log line. `failed` is a delivery outcome, never an enqueue.
pub fn record_usage_delivery(
    registry: &Arc<Registry>,
    failed: bool,
    spilled: bool,
    outbox_len: usize,
) {
    if failed {
        registry
            .counter_with(USAGE_DELIVERY_FAILURES_METRIC, &[])
            .inc();
    }
    if spilled {
        registry.counter_with(USAGE_SPILLED_METRIC, &[]).inc();
    }
    registry
        .gauge_with(USAGE_OUTBOX_METRIC, &[])
        .set(outbox_len as f64);
}

/// Record one successful upstream call's latency. The histogram is registered
/// lazily on first call per provider_key so the metric shows up in `/metrics` the moment
/// the first request lands.
pub fn record_provider_latency(registry: &Arc<Registry>, provider_key: &str, elapsed: Duration) {
    let seconds = elapsed.as_secs_f64();
    let provider = [("provider", provider_key)];
    registry
        .histogram_with(PROVIDER_LATENCY_METRIC, LATENCY_BUCKETS_SECONDS, &provider)
        .observe(seconds);
    registry
        .counter_with(PROVIDER_REQUESTS_METRIC, &provider)
        .inc();
}

/// Record one failed upstream call. Same name layout as `record_provider_latency`
/// but increments the error counter instead.
pub fn record_provider_error(registry: &Arc<Registry>, provider_key: &str) {
    registry
        .counter_with(PROVIDER_ERRORS_METRIC, &[("provider", provider_key)])
        .inc();
}

/// Convenience: one-shot wrapper that observes success or error based on `Result`.
pub fn record_provider_outcome(
    registry: &Arc<Registry>,
    provider_key: &str,
    elapsed: Duration,
    result: &Result<(), ()>,
) {
    match result {
        Ok(()) => record_provider_latency(registry, provider_key, elapsed),
        Err(()) => record_provider_error(registry, provider_key),
    }
}

/// Record a decider arm's training state (`DeciderProvider::trained()`) into the
/// shared `biota_metrics::Registry` so `/metrics` exposes witness count, trained
/// status, and holdout accuracy per `provider` label.
pub fn record_decider_trained(
    registry: &Arc<Registry>,
    provider_key: &str,
    witnesses: usize,
    holdout: Option<f64>,
) {
    let labels = [("provider", provider_key)];
    registry
        .gauge_with(DECIDER_WITNESSES_METRIC, &labels)
        .set(witnesses as f64);
    registry
        .gauge_with(DECIDER_TRAINED_METRIC, &labels)
        .set(if holdout.is_some() { 1.0 } else { 0.0 });
    if let Some(accuracy) = holdout {
        registry
            .gauge_with(DECIDER_HOLDOUT_ACCURACY_METRIC, &labels)
            .set(accuracy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_provider_latency_writes_the_known_metric_names() {
        let registry = Arc::new(Registry::new());
        record_provider_latency(&registry, "openai-east", Duration::from_millis(120));
        let rendered = registry.render();
        assert!(
            rendered.contains(
                "ptyktos_provider_request_duration_seconds_count{provider=\"openai-east\"} 1"
            ),
            "registry output must contain the per-provider latency histogram; got:\n{rendered}"
        );
        assert!(
            rendered.contains("ptyktos_provider_requests_total{provider=\"openai-east\"} 1"),
            "registry output must contain the per-provider request counter; got:\n{rendered}"
        );
        assert!(
            rendered.lines().filter(|l| !l.starts_with('#')).all(|l| l
                .split(['{', ' '])
                .next()
                .is_some_and(|n| n
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':'))),
            "every metric name must be legal Prometheus; got:\n{rendered}"
        );
    }

    #[test]
    fn record_provider_error_writes_only_the_error_counter() {
        let registry = Arc::new(Registry::new());
        record_provider_error(&registry, "openai-west");
        let rendered = registry.render();
        assert!(rendered.contains("ptyktos_provider_errors_total{provider=\"openai-west\"} 1"));
        assert!(!rendered.contains("ptyktos_provider_request_duration_seconds"));
    }

    #[test]
    fn histogram_observes_within_known_bucket_layout() {
        let registry = Arc::new(Registry::new());
        record_provider_latency(&registry, "openai-n", Duration::from_millis(250));
        let rendered = registry.render();
        // The 0.25s bucket must be present (we observed 0.25s exactly) and have count 1.
        assert!(
            rendered.contains("ptyktos_provider_request_duration_seconds_bucket{provider=\"openai-n\",le=\"0.25\"} 1"),
            "the 0.25 bucket is inclusive, so it holds the 0.25s observation; got:\n{rendered}"
        );
    }

    #[test]
    fn record_decider_trained_writes_witnesses_trained_and_holdout_when_present() {
        let registry = Arc::new(Registry::new());
        record_decider_trained(&registry, "decider-a", 42, Some(0.95));
        let rendered = registry.render();
        assert!(rendered.contains("ptyktos_decider_witnesses{provider=\"decider-a\"} 42"));
        assert!(rendered.contains("ptyktos_decider_trained{provider=\"decider-a\"} 1"));
        assert!(rendered.contains("ptyktos_decider_holdout_accuracy{provider=\"decider-a\"} 0.95"));
    }

    #[test]
    fn record_decider_trained_omits_holdout_when_untrained() {
        let registry = Arc::new(Registry::new());
        record_decider_trained(&registry, "decider-b", 0, None);
        let rendered = registry.render();
        assert!(rendered.contains("ptyktos_decider_witnesses{provider=\"decider-b\"} 0"));
        assert!(rendered.contains("ptyktos_decider_trained{provider=\"decider-b\"} 0"));
        assert!(!rendered.contains("ptyktos_decider_holdout_accuracy"));
    }

    #[test]
    fn spend_counters_carry_the_tenant_lane_model_and_stream_labels() {
        let registry = Arc::new(Registry::new());
        record_tokens(&registry, "acme", Some("eu-1"), "gpt-x", 7, 3, true);
        record_spend_cents(&registry, "acme", Some("eu-1"), "gpt-x", 5, true);
        let rendered = registry.render();
        for expected in [
            "ptyktos_gateway_spend_cents_total{",
            "ptyktos_gateway_tokens_total{",
            "tenant=\"acme\"",
            "lane=\"eu-1\"",
            "model=\"gpt-x\"",
            "streamed=\"true\"",
            "kind=\"prompt\"",
            "kind=\"completion\"",
        ] {
            assert!(
                rendered.contains(expected),
                "missing {expected}; got:\n{rendered}"
            );
        }
        // 7 prompt + 3 completion tokens, 5 cents.
        assert!(
            rendered.lines().any(
                |line| line.starts_with("ptyktos_gateway_spend_cents_total{")
                    && line.ends_with(" 5")
            ),
            "spend counter must sum to 5 cents; got:\n{rendered}"
        );
        assert!(
            rendered
                .lines()
                .any(|line| line.starts_with("ptyktos_gateway_tokens_total{")
                    && line.contains("kind=\"prompt\"")
                    && line.ends_with(" 7")),
            "prompt token counter must be 7; got:\n{rendered}"
        );
    }

    #[test]
    fn a_budget_refusal_has_its_own_counter() {
        let registry = Arc::new(Registry::new());
        record_budget_refusal(&registry, "acme", None, "gpt-x");
        let rendered = registry.render();
        assert!(rendered.contains("ptyktos_gateway_budget_refusals_total{"));
        assert!(rendered.contains("tenant=\"acme\""));
        assert!(rendered.contains("model=\"gpt-x\""));
    }
}
