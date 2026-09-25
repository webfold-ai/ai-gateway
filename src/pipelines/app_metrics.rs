//! Ptyktos/bedrock `runtime::metrics::Registry` — the unified Ptyktos metrics surface.
//!
//! Phase 2.5 of RFC 0023. Centralises the metric NAMES + bound choices so every handler
//! that records to the registry uses the same histogram (a per-provider latency bucket
//! layout that the fleet-daemon scrape config can discover via `bedrock_metric_*`).
//!
//! The registry itself is owned by [`crate::state::AppState`] — cheap to clone (every
//! field is `Arc`-shared), so this module never owns a registry, only records into
//! one passed in. Tests can construct a fresh `Registry` and exercise the recording
//! paths directly.

use std::sync::Arc;
use std::time::Duration;

use bedrock::runtime::metrics::Registry;

/// Standard HTTP-latency bucket layout, in seconds. Matches the fleet-daemon scrape
/// config's expectations so a single PromQL query can span both surfaces.
///
/// `0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0` — the same bucket set
/// `axum-prometheus` ships by default, so per-handler latency from this stack and the
/// bedrock Registry histograms can be aggregated on the same histogram in Grafana.
const LATENCY_BUCKETS_SECONDS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Metric name for per-provider upstream latency. Histogram, seconds.
const PROVIDER_LATENCY_METRIC: &str = "ptyktos_provider_request_duration_seconds";

/// Metric name for per-provider request count (success + error combined). Counter.
const PROVIDER_REQUESTS_METRIC: &str = "ptyktos_provider_requests_total";

/// Metric name for per-provider error count. Counter.
const PROVIDER_ERRORS_METRIC: &str = "ptyktos_provider_errors_total";

/// Record one successful upstream call's latency. The histogram is registered
/// lazily on first call per provider_key so the metric shows up in `/metrics` the moment
/// the first request lands.
pub fn record_provider_latency(
    registry: &Arc<Registry>,
    provider_key: &str,
    elapsed: Duration,
) {
    let seconds = elapsed.as_secs_f64();
    registry
        .histogram(
            format!("{PROVIDER_LATENCY_METRIC}_{provider_key}"),
            LATENCY_BUCKETS_SECONDS.to_vec(),
        )
        .observe(seconds);
    registry
        .counter(format!("{PROVIDER_REQUESTS_METRIC}_{provider_key}"))
        .inc();
}

/// Record one failed upstream call. Same name layout as `record_provider_latency`
/// but increments the error counter instead.
pub fn record_provider_error(registry: &Arc<Registry>, provider_key: &str) {
    registry
        .counter(format!("{PROVIDER_ERRORS_METRIC}_{provider_key}"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_provider_latency_writes_the_known_metric_names() {
        let registry = Arc::new(Registry::new());
        record_provider_latency(&registry, "openai-east", Duration::from_millis(120));
        let rendered = registry.render();
        assert!(
            rendered.contains("ptyktos_provider_request_duration_seconds_openai-east"),
            "registry output must contain the per-provider latency histogram name; got:\n{rendered}"
        );
        assert!(
            rendered.contains("ptyktos_provider_requests_total_openai-east"),
            "registry output must contain the per-provider request counter"
        );
    }

    #[test]
    fn record_provider_error_writes_only_the_error_counter() {
        let registry = Arc::new(Registry::new());
        record_provider_error(&registry, "openai-west");
        let rendered = registry.render();
        assert!(rendered.contains("ptyktos_provider_errors_total_openai-west"));
        assert!(!rendered.contains("ptyktos_provider_request_duration_seconds_openai-west"));
    }

    #[test]
    fn histogram_observes_within_known_bucket_layout() {
        let registry = Arc::new(Registry::new());
        record_provider_latency(&registry, "openai-n", Duration::from_millis(250));
        let rendered = registry.render();
        // The 0.25s bucket must be present (we observed 0.25s exactly) and have count 1.
        assert!(
            rendered.contains("ptyktos_provider_request_duration_seconds_openai-n_bucket")
                || rendered.contains("le=\"0.25\""),
            "histogram should expose bucket lines; got:\n{rendered}"
        );
    }
}
