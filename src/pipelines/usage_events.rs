//! The rated usage event, the append-only log of them, and the projections over it.
//!
//! ## Why an event, not a counter
//!
//! The spend meter used to be a mutable counter: it charged an estimate before the provider's
//! usage arrived and then only ever added to it. A counter cannot answer "what did request X
//! cost", cannot be recomputed, and cannot be reconciled with the billing stack - so a lower
//! authoritative cost had nowhere to land except a correction entry, which is a second
//! mutation of a money figure. This module is the record that replaces it: one immutable,
//! rated event per request, idempotent by request id, and every number the gateway shows is a
//! fold over those events.
//!
//! ## The shapes, and whose they are
//!
//! * [`RatedUsageEvent`] - our schema (`webfold.usage.v1`): request id, tenant, key, served
//!   name, provider, tokens by class, latency, the price version applied, the cost, and an
//!   explicit `estimated` flag for the case where the provider sent no usage at all.
//! * [`UsageEventLog`] - the append-only log: `append` refuses a request id it already holds,
//!   so a retry of the same request is the same record, never a second charge. It is the source
//!   of [`UsageEventLog::fold`], which is the only way spend is read back.
//! * [`EstimateProjection`] - the mid-stream estimate, a SEPARATE and labelled projection
//!   (every row carries `estimated: true`). The quota / budget guard reads it while a stream is
//!   open; it is never the ledger and it is cleared when the settled event is appended.
//! * [`UsageSink`] - where the event is delivered. [`OpenMeterSink`] posts the CloudEvent that
//!   the billing stack already consumes (`webfold-saas-api`'s `src/billing/openmeter.rs` posts
//!   the same `POST /api/v1/events`; `src/billing/settlement.rs` reads the meter totals back).
//!
//! ## What a fold is
//!
//! [`UsageEventLog::fold`] groups the tenant's events by `(served name, key, day)` and sums the
//! token classes and the cost. It takes a `limit_cents` only to annotate the row with the
//! ceiling it is measured against - it never writes anything. Append-only input, pure function,
//! same answer every time: the `/spend` row is a projection, never a mutated counter.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The event schema version. A field added compatibly keeps the major; a field removed or a
/// unit changed bumps it.
pub const SCHEMA_VERSION: &str = "webfold.usage.v1";

/// The meter the gateway's usage events are recorded under. It is the meter `webfold-saas-api`
/// already records a gateway call as (`src/ai_gateway.rs` records `llm.tokens`), so the
/// gateway's own event lands on the meter the settlement prices (`src/usage.rs` `METERS`,
/// `src/billing/settlement.rs`).
pub const LLM_TOKENS_METER: &str = "llm.tokens";

/// The name of the served entry (the provider's id as the gateway routed it).
pub type ServedName = String;

/// The price applied to a token count: integer cents per 1,000 tokens, and the currency.
///
/// The version string is what an event records so a cost can be re-derived later: it carries
/// both numbers, so two events at different prices are distinguishable from the record alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    pub cents_per_1k_tokens: u64,
    pub currency: String,
}

impl Price {
    pub fn new(cents_per_1k_tokens: u64, currency: impl Into<String>) -> Self {
        Self {
            cents_per_1k_tokens,
            currency: currency.into(),
        }
    }

    /// The version of the price applied: the exact pair the cost was computed from.
    pub fn version(&self) -> String {
        format!(
            "cents-per-1k={}:currency={}",
            self.cents_per_1k_tokens, self.currency
        )
    }

    /// Cents for `tokens`, the same integer arithmetic the budget gate uses
    /// (`BudgetConfig::cost_for_tokens`), so the event and the guard cannot disagree.
    pub fn cost_for_tokens(&self, tokens: u64) -> u64 {
        tokens.saturating_mul(self.cents_per_1k_tokens) / 1000
    }
}

/// The token counts of one request, by class. `cached` is the prompt tokens the provider
/// reported as served from its cache (`usage.prompt_tokens_details.cached_tokens`); it is a
/// subset of `input`, not an addition to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    pub input: u32,
    pub output: u32,
    pub cached: u32,
}

impl TokenCounts {
    pub fn total(&self) -> u64 {
        u64::from(self.input).saturating_add(u64::from(self.output))
    }
}

/// One immutable, rated usage record. Serialized as the event body (and embedded in the
/// CloudEvent `data`); the `request_id` is the idempotency key of the whole record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatedUsageEvent {
    pub schema: String,
    /// The idempotency key. A retry or a re-delivery of the same request carries the same id.
    pub request_id: String,
    pub tenant: String,
    /// The calling key / lane, when the request carried one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The meter the billing stack records it under.
    pub meter: String,
    #[serde(rename = "model")]
    pub served: ServedName,
    pub provider: String,
    pub tokens_input: u32,
    pub tokens_output: u32,
    pub tokens_cached: u32,
    pub latency_ms: u64,
    /// The price version applied (see [`Price::version`]).
    pub price_version: String,
    pub cost_cents: u64,
    /// `true` when the provider sent no usage: the token count is the gateway's fallback and
    /// the cost is an ESTIMATE, explicitly unknown, never presented as a measured figure.
    pub estimated: bool,
    pub occurred_at: u64,
}

impl RatedUsageEvent {
    /// The token counts as the typed struct.
    pub fn tokens(&self) -> TokenCounts {
        TokenCounts {
            input: self.tokens_input,
            output: self.tokens_output,
            cached: self.tokens_cached,
        }
    }

    /// The day the event falls on, UTC (`YYYY-MM-DD`), the fold's date key.
    pub fn day(&self) -> String {
        DateTime::<Utc>::from_timestamp(self.occurred_at as i64, 0)
            .map(|t| t.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "1970-01-01".to_string())
    }

    /// The CloudEvent body for this event, the shape `webfold-saas-api`'s OpenMeter client posts
    /// (`billing/openmeter.rs::cloud_event`): `id` is the idempotency key, `source` the emitter,
    /// `type` the meter, `subject` the customer and `data.value` the quantity. Our own fields
    /// ride beside `value` in `data`, which OpenMeter stores with the event.
    pub fn cloud_event(&self, source: &str) -> Value {
        let time = DateTime::<Utc>::from_timestamp(self.occurred_at as i64, 0)
            .unwrap_or_default()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut data = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(object) = data.as_object_mut() {
            object.insert("value".to_string(), json!(self.tokens().total()));
        }
        json!({
            "specversion": "1.0",
            "id": self.request_id,
            "source": source,
            "type": self.meter,
            "subject": self.tenant,
            "time": time,
            "data": data,
        })
    }
}

/// One row of the `/spend` fold: the tenant's events grouped by `(served name, key, day)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendRow {
    pub tenant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(rename = "model")]
    pub served: ServedName,
    pub day: String,
    pub events: u64,
    pub tokens_input: u64,
    pub tokens_output: u64,
    pub tokens_cached: u64,
    pub cost_cents: u64,
    /// The part of `cost_cents` from events whose provider sent no usage (`estimated`).
    pub estimated_cents: u64,
    pub limit_cents: u64,
}

/// The append-only event log. Cheap to clone (Arc-shared); `append` is the only mutation.
#[derive(Clone, Default)]
pub struct UsageEventLog {
    inner: Arc<Mutex<LogInner>>,
}

#[derive(Default)]
struct LogInner {
    events: Vec<RatedUsageEvent>,
    seen: BTreeSet<String>,
}

impl UsageEventLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append `event` unless its request id is already recorded. `true` means this call is the
    /// one that recorded it (and therefore the one that may charge); `false` is a duplicate -
    /// the same request delivered twice does not double the spend.
    pub fn append(&self, event: RatedUsageEvent) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if !inner.seen.insert(event.request_id.clone()) {
            return false;
        }
        inner.events.push(event);
        true
    }

    /// Every event, in append order. The input of every projection.
    pub fn events(&self) -> Vec<RatedUsageEvent> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .events
            .clone()
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .events
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the request id is already recorded.
    pub fn contains(&self, request_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .seen
            .contains(request_id)
    }

    /// The tenant's spend as a fold over its events: one row per `(served name, key, day)`,
    /// ordered deterministically. `limit_cents` is annotation only; nothing here is written.
    pub fn fold(&self, tenant: &str, limit_cents: u64) -> Vec<SpendRow> {
        let events = self.events();
        self.fold_events(events.iter().filter(|e| e.tenant == tenant), limit_cents)
    }

    /// The fold over any iterator of events - the pure form, so a test can fold a hand-built
    /// sequence without an append.
    pub fn fold_events<'a, I>(&self, events: I, limit_cents: u64) -> Vec<SpendRow>
    where
        I: Iterator<Item = &'a RatedUsageEvent>,
    {
        let mut rows: BTreeMap<(ServedName, Option<String>, String), SpendRow> = BTreeMap::new();
        for event in events {
            let day = event.day();
            let row = rows
                .entry((event.served.clone(), event.key.clone(), day.clone()))
                .or_insert_with(|| SpendRow {
                    tenant: event.tenant.clone(),
                    key: event.key.clone(),
                    served: event.served.clone(),
                    day,
                    events: 0,
                    tokens_input: 0,
                    tokens_output: 0,
                    tokens_cached: 0,
                    cost_cents: 0,
                    estimated_cents: 0,
                    limit_cents,
                });
            row.events += 1;
            row.tokens_input += u64::from(event.tokens_input);
            row.tokens_output += u64::from(event.tokens_output);
            row.tokens_cached += u64::from(event.tokens_cached);
            row.cost_cents += event.cost_cents;
            if event.estimated {
                row.estimated_cents += event.cost_cents;
            }
        }
        rows.into_values().collect()
    }

    /// The tenant's total spend, summed from the fold (never a separate counter).
    pub fn total_cents(&self, tenant: &str) -> u64 {
        self.fold(tenant, 0).iter().map(|row| row.cost_cents).sum()
    }
}

/// One in-flight request's estimate. Every row is labelled `estimated: true` by construction:
/// this projection is what the guard reads while the settled usage is not yet known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Estimate {
    pub request_id: String,
    pub tenant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(rename = "model")]
    pub served: ServedName,
    pub tokens: u64,
    pub cost_cents: u64,
    /// Always `true`: a constant, so no reader can mistake this for the ledger.
    pub estimated: bool,
}

/// The mid-stream estimate projection: one row per open request, replaced as the stream
/// advances and cleared when the settled event is appended. Separate from
/// [`UsageEventLog`] on purpose - the guard needs a number now, the ledger needs the truth
/// later, and the two are never the same object.
#[derive(Clone, Default)]
pub struct EstimateProjection {
    inner: Arc<Mutex<BTreeMap<String, Estimate>>>,
}

impl EstimateProjection {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set (or replace) the estimate for a request.
    pub fn set(&self, estimate: Estimate) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(estimate.request_id.clone(), estimate);
    }

    /// The settled event supersedes the estimate: remove it.
    pub fn clear(&self, request_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(request_id);
    }

    /// The tenant's live estimate, the number the budget guard projects against.
    pub fn total_cents(&self, tenant: &str) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|e| e.tenant == tenant)
            .map(|e| e.cost_cents)
            .sum()
    }

    /// Every live estimate (for `/spend`'s labelled section and for tests).
    pub fn snapshot(&self) -> Vec<Estimate> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Where an appended event is delivered. The log is the record; the sink is how the same record
/// reaches the billing stack's store. A delivery failure is logged, never a reason to lose the
/// local record or to refuse the request (the gateway keeps serving; the event stays in the log).
pub trait UsageSink: Send + Sync {
    fn name(&self) -> &'static str;
    fn deliver(&self, event: &RatedUsageEvent) -> Result<(), String>;
}

/// A sink that records nothing (the default: no billing endpoint configured).
#[derive(Debug, Clone, Copy, Default)]
pub struct NullSink;

impl UsageSink for NullSink {
    fn name(&self) -> &'static str {
        "null"
    }

    fn deliver(&self, _event: &RatedUsageEvent) -> Result<(), String> {
        Ok(())
    }
}

/// The OpenMeter ingest sink: the same `POST /api/v1/events` CloudEvent the saas-api's
/// `OpenMeter::record_usage` sends, so the gateway's event lands in the store the settlement
/// reads. Configured by `OPENMETER_URL` (the record layer), with `OPENMETER_API_KEY` and
/// `OPENMETER_SOURCE` (default `ai-gateway`) as the saas-api's client has them.
#[derive(Clone)]
pub struct OpenMeterSink {
    url: String,
    api_key: Option<String>,
    source: String,
    client: reqwest::Client,
}

impl OpenMeterSink {
    pub fn new(url: impl Into<String>, api_key: Option<String>, source: impl Into<String>) -> Self {
        Self {
            url: url.into().trim_end_matches('/').to_string(),
            api_key,
            source: source.into(),
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .connect_timeout(std::time::Duration::from_secs(2))
                .build()
                .expect("usage sink HTTP client"),
        }
    }

    /// From the environment: `OPENMETER_URL` enables it; the key and source are optional.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("OPENMETER_URL")
            .ok()
            .filter(|u| !u.is_empty())?;
        Some(Self::new(
            url,
            std::env::var("OPENMETER_API_KEY")
                .ok()
                .filter(|k| !k.is_empty()),
            std::env::var("OPENMETER_SOURCE").unwrap_or_else(|_| "ai-gateway".to_string()),
        ))
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Deliver asynchronously when a runtime is available: the SSE loop must not block on the
    /// billing endpoint. Without a runtime (a unit test) the request is not sent.
    fn spawn_delivery(&self, body: String) -> Result<(), String> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| "no tokio runtime: event kept in the log, not delivered".to_string())?;
        let client = self.client.clone();
        let url = format!("{}/api/v1/events", self.url);
        let api_key = self.api_key.clone();
        handle.spawn(async move {
            let mut request = client
                .post(&url)
                .header("content-type", "application/cloudevents+json")
                .body(body);
            if let Some(key) = api_key {
                request = request.bearer_auth(key);
            }
            match request.send().await {
                Ok(response) if response.status().is_success() => {}
                Ok(response) => tracing::warn!(
                    status = response.status().as_u16(),
                    "usage event delivery was refused by the record layer"
                ),
                Err(error) => tracing::warn!(error = %error, "usage event delivery failed"),
            }
        });
        Ok(())
    }
}

impl UsageSink for OpenMeterSink {
    fn name(&self) -> &'static str {
        "openmeter"
    }

    fn deliver(&self, event: &RatedUsageEvent) -> Result<(), String> {
        let body = event.cloud_event(&self.source).to_string();
        self.spawn_delivery(body)
    }
}

/// The log and the sink together: append first (the record), then deliver (best effort).
#[derive(Clone)]
pub struct UsageRecorder {
    pub log: UsageEventLog,
    pub estimates: EstimateProjection,
    sink: Arc<dyn UsageSink>,
}

impl UsageRecorder {
    pub fn new(
        log: UsageEventLog,
        estimates: EstimateProjection,
        sink: Arc<dyn UsageSink>,
    ) -> Self {
        Self {
            log,
            estimates,
            sink,
        }
    }

    /// The default recorder: an in-memory log, an empty estimate projection, no delivery.
    pub fn in_memory() -> Self {
        Self::new(
            UsageEventLog::new(),
            EstimateProjection::new(),
            Arc::new(NullSink),
        )
    }

    /// From the environment: the OpenMeter sink when `OPENMETER_URL` is set, else the null sink.
    pub fn from_env() -> Self {
        let sink: Arc<dyn UsageSink> = match OpenMeterSink::from_env() {
            Some(sink) => Arc::new(sink),
            None => Arc::new(NullSink),
        };
        Self::new(UsageEventLog::new(), EstimateProjection::new(), sink)
    }

    /// Record `event`: `true` when it was new (and therefore the caller charges once), `false`
    /// when it was already recorded. A new event is delivered to the sink after the append.
    pub fn record(&self, event: RatedUsageEvent) -> bool {
        self.estimates.clear(&event.request_id);
        let new = self.log.append(event.clone());
        if new && let Err(error) = self.sink.deliver(&event) {
            tracing::warn!(error = %error, sink = self.sink.name(), "usage event not delivered");
        }
        new
    }

    pub fn sink_name(&self) -> &'static str {
        self.sink.name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(
        request_id: &str,
        tenant: &str,
        served: &str,
        total: u32,
        cost: u64,
    ) -> RatedUsageEvent {
        RatedUsageEvent {
            schema: SCHEMA_VERSION.to_string(),
            request_id: request_id.to_string(),
            tenant: tenant.to_string(),
            key: Some("k1".to_string()),
            meter: LLM_TOKENS_METER.to_string(),
            served: served.to_string(),
            provider: "openai".to_string(),
            tokens_input: total,
            tokens_output: 0,
            tokens_cached: 0,
            latency_ms: 12,
            price_version: Price::new(100, "USD").version(),
            cost_cents: cost,
            estimated: false,
            occurred_at: 1_767_000_000,
        }
    }

    #[test]
    fn the_price_version_carries_the_numbers_the_cost_came_from() {
        let price = Price::new(100, "USD");
        assert_eq!(price.version(), "cents-per-1k=100:currency=USD");
        assert_eq!(price.cost_for_tokens(10), 1);
        assert_eq!(price.cost_for_tokens(1_000), 100);
        assert_ne!(price.version(), Price::new(101, "USD").version());
    }

    #[test]
    fn append_is_idempotent_by_request_id() {
        let log = UsageEventLog::new();
        assert!(log.append(event("r1", "acme", "m", 10, 1)));
        assert!(
            !log.append(event("r1", "acme", "m", 10, 1)),
            "the same request id is the same record"
        );
        assert_eq!(log.len(), 1);
        assert_eq!(log.fold("acme", 100)[0].cost_cents, 1);
    }

    #[test]
    fn the_fold_groups_by_served_key_and_day_and_sums() {
        let log = UsageEventLog::new();
        log.append(event("r1", "acme", "m1", 10, 1));
        log.append(event("r2", "acme", "m1", 20, 2));
        log.append(event("r3", "acme", "m2", 30, 3));
        log.append(event("r4", "globex", "m1", 40, 4));
        let rows = log.fold("acme", 100);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].served, "m1");
        assert_eq!(rows[0].events, 2);
        assert_eq!(rows[0].tokens_input, 30);
        assert_eq!(rows[0].cost_cents, 3);
        assert_eq!(rows[0].limit_cents, 100);
        assert_eq!(rows[1].served, "m2");
        assert_eq!(log.total_cents("acme"), 6);
        assert_eq!(log.total_cents("globex"), 4);
        // The fold is recomputable: the same events give the same rows.
        assert_eq!(rows, log.fold("acme", 100));
    }

    #[test]
    fn the_estimated_part_of_a_row_is_labelled() {
        let log = UsageEventLog::new();
        log.append(event("r1", "acme", "m", 10, 1));
        let mut estimate = event("r2", "acme", "m", 20, 2);
        estimate.estimated = true;
        log.append(estimate);
        let row = &log.fold("acme", 100)[0];
        assert_eq!(row.cost_cents, 3);
        assert_eq!(row.estimated_cents, 2, "only the unknown-usage event");
    }

    #[test]
    fn the_estimate_projection_is_separate_and_labelled() {
        let recorder = UsageRecorder::in_memory();
        recorder.estimates.set(Estimate {
            request_id: "r1".into(),
            tenant: "acme".into(),
            key: None,
            served: "m".into(),
            tokens: 8,
            cost_cents: 8,
            estimated: true,
        });
        assert_eq!(recorder.estimates.total_cents("acme"), 8);
        assert!(recorder.log.is_empty(), "the estimate is not an event");
        assert!(recorder.estimates.snapshot()[0].estimated);
        // The settled event supersedes it.
        recorder.record(event("r1", "acme", "m", 3, 3));
        assert!(recorder.estimates.is_empty());
        assert_eq!(recorder.log.total_cents("acme"), 3);
    }

    #[test]
    fn the_cloud_event_is_the_saas_api_shape() {
        let e = event("r1", "acme", "m", 10, 1);
        let ce = e.cloud_event("ai-gateway");
        assert_eq!(ce["specversion"], "1.0");
        assert_eq!(ce["id"], "r1");
        assert_eq!(ce["source"], "ai-gateway");
        assert_eq!(ce["type"], "llm.tokens");
        assert_eq!(ce["subject"], "acme");
        assert_eq!(ce["data"]["value"], 10);
        assert_eq!(ce["data"]["model"], "m");
        assert_eq!(ce["data"]["estimated"], false);
        assert_eq!(ce["data"]["price_version"], e.price_version);
    }
}
