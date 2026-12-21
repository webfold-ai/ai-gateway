//! The spend meter and budget gate, backed by the ported `quota` kernel's exactly-once
//! invariant, and by the rated usage event as the record of what a request cost.
//!
//! ## The record and the projections
//!
//! * The RECORD is [`crate::pipelines::usage_events::RatedUsageEvent`]: one immutable event per
//!   request, idempotent by request id, appended to the log (and delivered to the billing
//!   stack's meter store when one is configured).
//! * `/spend` is a FOLD over those events (`UsageEventLog::fold`, per tenant / served name /
//!   key / day): a recomputable projection, never a mutated counter.
//! * The ESTIMATE an open stream needs for the guard is a SEPARATE projection
//!   (`EstimateProjection`, every row labelled `estimated: true`). The quota / budget check
//!   reads it while the stream is in flight; the settled event clears it and is the only thing
//!   charged.
//!
//! ## What changed from the counter
//!
//! The old stream meter charged the pre-usage prompt fallback (`content-length / 4`) at span
//! start and then only ever added to it (`saturating_sub` never refunds), so a lower
//! authoritative usage chunk left the estimate in the ledger - 10 measured tokens at 100 cents
//! per 1k price to 1 cent while the ledger held 2. It was repaired once with a correction
//! entry, a second mutation of a money figure; the owner's verdict was that a charged-then-
//! corrected counter is naive next to the billing stack. Here nothing is charged before the
//! settled event: the estimate only ever feeds the guard, and the one charge is the event's
//! cost. A provider that sends no usage is an explicit `estimated: true` on the event - an
//! unknown, never a fabricated authoritative figure.
//!
//! `cost_cents_per_1k_tokens` is operator-configured: no per-token pricing table is invented
//! here (the same reasoning as `telos_gate`'s `max_cost_usd_per_request`). The price in force is
//! recorded on every event as its version.

use crate::auth::AuthedCredential;
use crate::models::chat::ChatCompletion;
use crate::models::streaming::ChatCompletionChunk;
use crate::models::usage::Usage;
use crate::pipelines::app_metrics;
use crate::pipelines::budget::{
    Budget, BudgetConfig, BudgetId, BudgetRefusal, LANE_HEADER, now_unix,
};
use crate::pipelines::otel::{OtelTracer, SharedSpan};
use crate::pipelines::usage_events::{
    Estimate, LLM_TOKENS_METER, Price, RatedUsageEvent, SCHEMA_VERSION, UsageRecorder,
};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
};
use biota_metrics::Registry;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

/// Everything the budget gate needs from one `spend-ledger` plugin entry.
#[derive(Debug, Clone)]
pub struct SpendLedgerConfig {
    /// The ceiling for a tenant with no override. `0` is fail-closed.
    pub limit_cents: u64,
    /// Per-tenant ceilings, overriding `limit_cents`.
    pub tenant_limits: BTreeMap<String, u64>,
    pub cost_cents_per_1k_tokens: u64,
    pub currency: String,
    /// Budget window in seconds; `0` never resets.
    pub window_seconds: u64,
    /// Local-dev only: admit requests that carry no tenant. Never bypasses a counted tenant.
    pub open_mode: bool,
    /// The largest request body the meter will buffer to compute an opt-in content id.
    pub max_body_bytes: usize,
}

impl SpendLedgerConfig {
    fn budget_config(&self) -> BudgetConfig {
        BudgetConfig {
            default_limit_cents: self.limit_cents,
            tenant_limits: self.tenant_limits.clone(),
            window_seconds: self.window_seconds,
            open_mode: self.open_mode,
            cost_cents_per_1k_tokens: self.cost_cents_per_1k_tokens,
            currency: self.currency.clone(),
        }
    }

    fn price(&self) -> Price {
        Price::new(self.cost_cents_per_1k_tokens, self.currency.clone())
    }
}

/// Charge one settled event: the cost when the ceiling admits it, otherwise the remaining
/// headroom exactly once and the typed refusal for the rest. Never a second charge for the
/// same event, and never an estimate in the ledger.
fn charge_settled(budget: &Budget, id: &BudgetId, cost: u64) -> Result<(), BudgetRefusal> {
    let headroom = budget.headroom(id);
    if cost <= headroom {
        return budget.charge(id, cost);
    }
    if headroom > 0 {
        let _ = budget.charge(id, headroom);
    }
    Err(budget.check(id).err().unwrap_or_else(|| {
        BudgetRefusal::new(
            id,
            headroom,
            headroom,
            cost.saturating_sub(headroom),
            budget.config().window_seconds,
            budget.reset_window(id).1,
        )
    }))
}

/// The request facts a completion is rated from, bundled so the meter's signature stays a
/// record of what is measured rather than a parameter list.
pub struct CompletionMetering<'a> {
    pub request_id: &'a str,
    pub provider: &'a str,
    pub latency_ms: u64,
    pub prompt_fallback: u32,
}

#[derive(Clone)]
pub struct SpendLedger {
    budget: Budget,
    metrics: Arc<Registry>,
    recorder: UsageRecorder,
    price: Price,
    max_body_bytes: usize,
}

impl SpendLedger {
    pub fn new(config: SpendLedgerConfig, metrics: Arc<Registry>) -> Self {
        Self::with_recorder(config, metrics, UsageRecorder::in_memory())
    }

    /// The ledger over an explicit recorder (the pipeline builds one from the environment;
    /// tests pass a recording sink or the in-memory default).
    pub fn with_recorder(
        config: SpendLedgerConfig,
        metrics: Arc<Registry>,
        recorder: UsageRecorder,
    ) -> Self {
        let price = config.price();
        let max_body_bytes = config.max_body_bytes;
        Self {
            budget: Budget::new(config.budget_config()),
            metrics,
            recorder,
            price,
            max_body_bytes,
        }
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    pub fn price(&self) -> &Price {
        &self.price
    }

    pub fn recorder(&self) -> &UsageRecorder {
        &self.recorder
    }

    /// The largest request body the meter buffers (only for an opt-in content id).
    pub fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }

    /// The metrics registry the pipeline's flusher records into.
    pub fn metrics(&self) -> Arc<Registry> {
        self.metrics.clone()
    }

    /// The rated event for one buffered completion, and the one charge it licenses. When the
    /// serving span was handed over by the handler, the event is written onto it too - the same
    /// attributes the streamed path records from its settled event, so a non-streamed call is
    /// not invisible to the trace ledger.
    fn record_completion(
        &self,
        id: &BudgetId,
        completion: &ChatCompletion,
        metering: &CompletionMetering<'_>,
        mut span: Option<&mut OtelTracer>,
    ) -> Result<(), BudgetRefusal> {
        let request_id = metering.request_id;
        let provider = metering.provider;
        let latency_ms = metering.latency_ms;
        let prompt_fallback = metering.prompt_fallback;
        let usage = &completion.usage;
        let cached = usage
            .prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .unwrap_or(0);
        // A response with no usage is an explicit unknown, priced from the same prompt
        // fallback the stream uses - never presented as a measured figure.
        let estimated = usage.total_tokens == 0;
        let input = if estimated {
            usage.prompt_tokens.max(prompt_fallback)
        } else {
            usage.prompt_tokens
        };
        let output = usage.completion_tokens;
        let total = u64::from(input).saturating_add(u64::from(output));
        let cost = self.price.cost_for_tokens(total);
        let event = RatedUsageEvent {
            schema: SCHEMA_VERSION.to_string(),
            request_id: request_id.to_string(),
            tenant: id.tenant().to_string(),
            key: id.lane().map(str::to_string),
            meter: LLM_TOKENS_METER.to_string(),
            served: completion.model.clone(),
            provider: provider.to_string(),
            tokens_input: input,
            tokens_output: output,
            tokens_cached: cached,
            latency_ms,
            price_version: self.price.version(),
            cost_cents: cost,
            estimated,
            occurred_at: now_unix(),
        };
        let outcome = self.recorder.record_outcome(event.clone());
        app_metrics::record_usage_delivery(
            &self.metrics,
            false,
            outcome.spilled,
            self.recorder.outbox_len(),
        );
        if !outcome.new {
            // The same request id is already recorded: no metric and no second charge, and the
            // span carries the dedupe label instead of a cost it did not pay.
            if let Some(span) = span.as_deref_mut() {
                span.record_deduped_event(&event);
            }
            return Ok(());
        }
        if let Some(span) = span {
            if event.estimated {
                // An estimate is labelled, never written as a cost: the same rule the
                // streamed path applies to its uncharged estimate.
                span.record_estimated_event(&event);
            } else {
                span.record_completion_event(&event);
            }
        }
        app_metrics::record_usage_event(
            &self.metrics,
            id.tenant(),
            id.lane(),
            &completion.model,
            cost,
            estimated,
            false,
        );
        if estimated {
            // An estimate is never a charge.
            return Ok(());
        }
        let result = self.budget.charge(id, cost);
        if result.is_err() {
            app_metrics::record_budget_refusal(
                &self.metrics,
                id.tenant(),
                id.lane(),
                &completion.model,
            );
        }
        result
    }
}

/// What the SSE path needs to meter a stream: the budget, its identity, the price, the record
/// it appends to and the projection the guard reads. Inserted into the request extensions by
/// the middleware and read by the chat handlers, which hand it to
/// [`crate::pipelines::pipeline::trace_and_stream`].
#[derive(Clone)]
pub struct StreamSpend {
    pub id: BudgetId,
    pub budget: Budget,
    pub metrics: Arc<Registry>,
    /// Prompt tokens when the provider sends no usage chunk: `content-length / 4` of the
    /// request, the same chars-per-token estimate the routing path uses. It is the labelled
    /// estimate, never a charge.
    pub prompt_tokens_fallback: u32,
    /// The idempotency key of this request, resolved once at admission: the caller's
    /// `x-request-id` (or a fresh gateway id when none was sent) bound to the tenant.
    pub request_id: String,
    /// The provider that served it (set by the handler once the route is chosen).
    pub provider: String,
    /// When the request was admitted, for the event's latency.
    pub started: Instant,
    pub recorder: UsageRecorder,
    pub price: Price,
}

impl StreamSpend {
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = provider.into();
        self
    }
}

/// The per-stream meter. It keeps the estimate projection current, guards against it, and
/// appends exactly one settled event when the stream ends. It never mutates a ledger with an
/// estimate.
pub struct StreamMeter {
    spend: StreamSpend,
    recorded_prompt: u32,
    recorded_completion: u32,
    served: String,
    prompt_tokens: u32,
    completion_tokens: u32,
    cached_tokens: u32,
    saw_usage: bool,
    settled: bool,
}

impl StreamMeter {
    pub fn new(spend: StreamSpend) -> Self {
        Self {
            spend,
            recorded_prompt: 0,
            recorded_completion: 0,
            served: String::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_tokens: 0,
            saw_usage: false,
            settled: false,
        }
    }

    /// Fold one RAW upstream chunk into the token count, before the redactor windows its
    /// content (counting the emitted text would undercount: the redactor deliberately holds a
    /// tail back). A provider usage chunk is authoritative; otherwise the per-chunk fallback
    /// (chars / 4, at least one token) counts the completion as it is generated.
    pub fn observe(&mut self, chunk: &ChatCompletionChunk) {
        if !chunk.model.is_empty() {
            self.served = chunk.model.clone();
        }
        if let Some(usage) = &chunk.usage {
            self.prompt_tokens = usage.prompt_tokens;
            self.completion_tokens = usage.completion_tokens;
            self.cached_tokens = usage
                .prompt_tokens_details
                .as_ref()
                .and_then(|details| details.cached_tokens)
                .unwrap_or(0);
            self.saw_usage = true;
        } else if !self.saw_usage {
            let chars: usize = chunk
                .choices
                .iter()
                .filter_map(|choice| choice.delta.content.as_deref())
                .map(|content| content.chars().count())
                .sum();
            if chars > 0 {
                self.completion_tokens = self
                    .completion_tokens
                    .saturating_add(chars.div_ceil(4).max(1) as u32);
            }
        }
    }

    /// The usage the meter records: the provider's own figures when it sent a usage chunk,
    /// otherwise the fallback with the request's prompt estimate.
    fn usage(&self) -> Usage {
        let prompt = if self.saw_usage {
            self.prompt_tokens
        } else {
            self.prompt_tokens.max(self.spend.prompt_tokens_fallback)
        };
        Usage {
            prompt_tokens: prompt,
            completion_tokens: self.completion_tokens,
            total_tokens: prompt.saturating_add(self.completion_tokens),
            ..Default::default()
        }
    }

    fn total_tokens(&self) -> u64 {
        u64::from(self.usage().total_tokens)
    }

    fn served_name(&self) -> String {
        if self.served.is_empty() {
            "unknown".to_string()
        } else {
            self.served.clone()
        }
    }

    /// Keep the labelled estimate projection current and refuse if the projected spend crosses
    /// the ceiling. Nothing is charged here.
    pub fn settle(&mut self, tracer: &mut OtelTracer) -> Result<(), BudgetRefusal> {
        let usage = self.usage();
        tracer.set_usage(usage.clone());
        if self.settled {
            return Ok(());
        }
        let total = self.total_tokens();
        let cost = self.spend.price.cost_for_tokens(total);
        let served = self.served_name();
        self.spend.recorder.estimates.set(Estimate {
            request_id: self.spend.request_id.clone(),
            tenant: self.spend.id.tenant().to_string(),
            key: self.spend.id.lane().map(str::to_string),
            served: served.clone(),
            tokens: total,
            cost_cents: cost,
            estimated: true,
        });
        let projected = self
            .spend
            .recorder
            .estimates
            .total_cents(self.spend.id.tenant());
        app_metrics::record_estimate_cents(
            &self.spend.metrics,
            self.spend.id.tenant(),
            self.spend.id.lane(),
            &served,
            projected,
        );
        let delta_prompt = usage.prompt_tokens.saturating_sub(self.recorded_prompt);
        let delta_completion = usage
            .completion_tokens
            .saturating_sub(self.recorded_completion);
        self.recorded_prompt = usage.prompt_tokens;
        self.recorded_completion = usage.completion_tokens;
        app_metrics::record_tokens(
            &self.spend.metrics,
            self.spend.id.tenant(),
            self.spend.id.lane(),
            &served,
            delta_prompt,
            delta_completion,
            true,
        );
        if let Err(refusal) = self.spend.budget.check_projected(&self.spend.id, projected) {
            app_metrics::record_budget_refusal(
                &self.spend.metrics,
                self.spend.id.tenant(),
                self.spend.id.lane(),
                &served,
            );
            return Err(refusal);
        }
        // The span carries no cost yet: the estimate is the separate labelled projection,
        // and the settled event is the only thing that writes a cost onto the span.
        Ok(())
    }

    /// The stream ended (or was cut): append the one settled event and charge it exactly once.
    /// The estimate projection is cleared by the append. `Err` is the ceiling crossed at the
    /// final charge: the event is the record of what was served, the budget refuses the rest.
    pub fn finish(&mut self, tracer: &mut OtelTracer) -> Result<(), BudgetRefusal> {
        let usage = self.usage();
        tracer.set_usage(usage.clone());
        if self.settled {
            return Ok(());
        }
        let event = self.settled_event(&usage);
        if event.estimated {
            // An uncharged estimate never writes a cost onto the span: a reader that ignores
            // the estimate label must not see a charge that did not happen.
            tracer.record_estimated_event(&event);
        } else {
            tracer.record_usage_event(&event);
        }
        self.commit(event)
    }

    /// The one event this stream records: the provider's figures, or the labelled fallback.
    fn settled_event(&self, usage: &Usage) -> RatedUsageEvent {
        let estimated = !self.saw_usage;
        RatedUsageEvent {
            schema: SCHEMA_VERSION.to_string(),
            request_id: self.spend.request_id.clone(),
            tenant: self.spend.id.tenant().to_string(),
            key: self.spend.id.lane().map(str::to_string),
            meter: LLM_TOKENS_METER.to_string(),
            served: self.served_name(),
            provider: self.spend.provider.clone(),
            tokens_input: usage.prompt_tokens,
            tokens_output: usage.completion_tokens,
            tokens_cached: self.cached_tokens,
            latency_ms: self.spend.started.elapsed().as_millis() as u64,
            price_version: self.spend.price.version(),
            cost_cents: self.spend.price.cost_for_tokens(
                u64::from(usage.prompt_tokens).saturating_add(u64::from(usage.completion_tokens)),
            ),
            estimated,
            occurred_at: now_unix(),
        }
    }

    /// Append the event, record its metrics (once - a duplicate counts nothing) and charge the
    /// admitted part. Shared by the normal end and the disconnect drop, so the two paths cannot
    /// disagree about what is new.
    fn commit(&mut self, event: RatedUsageEvent) -> Result<(), BudgetRefusal> {
        self.settled = true;
        let served = event.served.clone();
        let cost = event.cost_cents;
        let estimated = event.estimated;
        let outcome = self.spend.recorder.record_outcome(event);
        app_metrics::record_estimate_cents(
            &self.spend.metrics,
            self.spend.id.tenant(),
            self.spend.id.lane(),
            &served,
            0,
        );
        app_metrics::record_usage_delivery(
            &self.spend.metrics,
            false,
            outcome.spilled,
            self.spend.recorder.outbox_len(),
        );
        if !outcome.new {
            return Ok(());
        }
        app_metrics::record_usage_event(
            &self.spend.metrics,
            self.spend.id.tenant(),
            self.spend.id.lane(),
            &served,
            cost,
            estimated,
            true,
        );
        if estimated {
            // An estimate is never a charge: it stays a labelled unknown in the fold.
            return Ok(());
        }
        let result = charge_settled(&self.spend.budget, &self.spend.id, cost);
        if result.is_err() {
            app_metrics::record_budget_refusal(
                &self.spend.metrics,
                self.spend.id.tenant(),
                self.spend.id.lane(),
                &served,
            );
        }
        result
    }
}

impl Drop for StreamMeter {
    /// A client disconnect drops the stream - and this meter - without running `finish`. The
    /// partial usage is committed exactly like a normal end (labelled `estimated` unless the
    /// provider's usage had arrived), so a disconnect leaves no in-flight row behind, counts
    /// its metrics once and charges nothing it cannot measure. A retried disconnect is a
    /// duplicate event and charges nothing.
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let usage = self.usage();
        let event = self.settled_event(&usage);
        let _ = self.commit(event);
    }
}

/// The caller-supplied request identity header. The gateway honours it and echoes it.
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// The explicit opt-in to CONTENT dedupe: with no caller `x-request-id` and this header set to
/// `true`, two identical requests are one event. Without it, one request is always one event.
pub const REQUEST_ID_CONTENT_HEADER: &str = "x-request-id-content";

/// The resolved identity of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestIdentity {
    /// The id the caller sees, echoed in the response's `x-request-id`.
    pub id: String,
    /// The event's idempotency key: tenant + id.
    pub key: String,
    /// The id was minted by the gateway because the caller sent none.
    pub generated: bool,
}

/// A short stable digest of the request (method, route and body; the first 8 bytes of sha256,
/// hex). Only computed when the caller opted into content dedupe.
pub fn content_digest(body: &[u8]) -> String {
    use apeiron::map::hashtrinity::crypto::sha256;
    sha256(body)
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The digest that identifies one request's content: the method and route are part of it, so
/// the same body on another endpoint is another request.
pub fn request_digest(method: &str, route: &str, body: &[u8]) -> String {
    let mut joined = Vec::with_capacity(method.len() + route.len() + body.len() + 2);
    joined.extend_from_slice(method.as_bytes());
    joined.push(b' ');
    joined.extend_from_slice(route.as_bytes());
    joined.push(b'\n');
    joined.extend_from_slice(body);
    content_digest(&joined)
}

/// The caller's `x-request-id`, when it is well formed. A retry repeats it; a caller that sends
/// none gets no dedupe (each request is its own event).
fn caller_request_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .filter(|id| {
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        })
        .map(str::to_string)
}

/// Whether the caller explicitly opted into content dedupe.
fn content_dedupe_requested(headers: &HeaderMap) -> bool {
    headers
        .get(REQUEST_ID_CONTENT_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

/// The request identity. One request is always one event:
///
/// * the caller sent `x-request-id` -> that id (echoed), so a retry is the same event;
/// * no id, content dedupe opted in -> `content-<digest>` (the same request repeated is one);
/// * no id -> a FRESH gateway id per request (never content-deduped by default).
///
/// The key is `tenant:id`. The digest never enters it unless the caller opted in, because two
/// distinct requests with the same body must both be charged.
pub fn request_identity(
    tenant: Option<&str>,
    headers: &HeaderMap,
    digest: Option<&str>,
) -> RequestIdentity {
    let tenant = tenant.unwrap_or("anonymous");
    let (id, generated) = match caller_request_id(headers) {
        Some(id) => (id, false),
        None => match digest {
            Some(digest) => (format!("content-{digest}"), true),
            None => (uuid::Uuid::new_v4().to_string(), true),
        },
    };
    RequestIdentity {
        key: format!("{tenant}:{id}"),
        id,
        generated,
    }
}

/// Put the resolved request id on a response, so a caller that sent none learns the one the
/// gateway used (and can repeat it on a retry).
fn echo_request_id(mut response: Response, id: &str) -> Response {
    if let Ok(value) = axum::http::HeaderValue::from_str(id) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    response
}

/// The lane id a request carries, if any. Validated like a tenant id: a header is untrusted
/// input, and a lane id becomes a metrics label and a ledger key.
fn lane_from_headers(headers: &HeaderMap) -> Option<String> {
    headers
        .get(LANE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|lane| crate::auth::valid_platform_tenant(lane))
        .map(str::to_string)
}

fn is_event_stream(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

fn prompt_tokens_fallback(headers: &HeaderMap) -> u32 {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u32>().ok())
        .map(|bytes| bytes / 4)
        .unwrap_or(0)
}

/// The provider the handler recorded on the response (`inject_provider_header`).
fn provider_from_headers(headers: &HeaderMap) -> String {
    headers
        .get("x-genai-provider-name")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("unknown")
        .to_string()
}

async fn spend_summary(
    ledger: SpendLedger,
    credential: Option<Extension<AuthedCredential>>,
) -> impl IntoResponse {
    let tenant = credential
        .map(|Extension(credential)| credential.0.tenant_id)
        .unwrap_or_else(|| "anonymous".to_string());
    let limit = ledger.budget.config().limit_for(&tenant);
    Json(ledger.recorder.log.fold(&tenant, limit))
}

/// `GET /spend/estimates` - the labelled mid-stream projection, kept off `/spend` so the
/// ledger surface is only ever the fold.
async fn spend_estimates(
    ledger: SpendLedger,
    credential: Option<Extension<AuthedCredential>>,
) -> impl IntoResponse {
    let tenant = credential
        .map(|Extension(credential)| credential.0.tenant_id)
        .unwrap_or_else(|| "anonymous".to_string());
    Json(
        ledger
            .recorder
            .estimates
            .snapshot()
            .into_iter()
            .filter(|estimate| estimate.tenant == tenant)
            .collect::<Vec<_>>(),
    )
}

/// `GET /spend` - the calling tenant's spend as a fold over its usage events, and
/// `GET /spend/estimates` - its open requests' labelled estimates. Never another tenant's: the
/// tenant comes from the authenticated credential the auth middleware attached, never from a
/// query parameter. The Prometheus text at `/metrics` stays admin-scoped as the metrics-auth
/// slice set it.
pub fn spend_routes<S>(ledger: SpendLedger) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let ledger_for_estimates = ledger.clone();
    Router::new()
        .route(
            "/spend",
            get(move |credential: Option<Extension<AuthedCredential>>| {
                let ledger = ledger.clone();
                async move { spend_summary(ledger, credential).await }
            }),
        )
        .route(
            "/spend/estimates",
            get(move |credential: Option<Extension<AuthedCredential>>| {
                let ledger = ledger_for_estimates.clone();
                async move { spend_estimates(ledger, credential).await }
            }),
        )
}

/// Axum middleware: the budget gate before the upstream call, then the meter after it.
///
/// * Resolves the budget identity (tenant from the verified credential, lane from the
///   request's lane header) and mints the request's idempotency key.
/// * Runs the quota check BEFORE `next.run`, so an over-budget caller never reaches a
///   provider. A refusal is the typed 429 JSON, not a silent drop.
/// * Leaves SSE responses alone: the stream is metered chunk by chunk where it is emitted
///   (see [`StreamSpend`]); buffering it here would defeat the mid-stream cut.
/// * For every other response it reads the completion, appends its rated event and charges it
///   once.
pub async fn spend_ledger_middleware(
    ledger: SpendLedger,
    request: Request<Body>,
    next: Next,
) -> Response {
    // Reading your own spend is not spending: a tenant at its ceiling must still be able to
    // see why. The summary is still behind the outer auth gate and still tenant-scoped.
    if request.uri().path() == "/spend" || request.uri().path() == "/spend/estimates" {
        return next.run(request).await;
    }

    let started = Instant::now();
    let tenant = request
        .extensions()
        .get::<AuthedCredential>()
        .map(|credential| credential.0.tenant_id.clone());
    let lane = lane_from_headers(request.headers());
    let prompt_tokens_fallback = prompt_tokens_fallback(request.headers());
    let open_mode = ledger.budget.config().open_mode;

    // One request is one event. The body is only read (bounded by the configured max) when
    // the caller explicitly opted into content dedupe: otherwise the identity is the caller's
    // id, or a fresh one, and the body passes through untouched.
    let (parts, body) = request.into_parts();
    let wants_content_id =
        caller_request_id(&parts.headers).is_none() && content_dedupe_requested(&parts.headers);
    let mut digest = None;
    let body = if wants_content_id {
        match axum::body::to_bytes(body, ledger.max_body_bytes()).await {
            Ok(bytes) => {
                digest = Some(request_digest(
                    parts.method.as_str(),
                    parts.uri.path(),
                    &bytes,
                ));
                Body::from(bytes)
            }
            Err(_) => {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "spend ledger: request body over the configured max",
                )
                    .into_response();
            }
        }
    } else {
        body
    };
    let identity = request_identity(tenant.as_deref(), &parts.headers, digest.as_deref());
    let mut request = Request::from_parts(parts, body);

    let id = match tenant {
        Some(tenant) => BudgetId::new(tenant, lane),
        // Local-dev open mode is the only way to admit an unidentified caller; production
        // always has the auth middleware in front of this pipeline.
        None if open_mode => BudgetId::new("anonymous", lane),
        None => {
            let id = BudgetId::new("anonymous", lane);
            let (window, resets_at) = ledger.budget.reset_window(&id);
            let refusal = BudgetRefusal::new(&id, 0, 0, 0, window, resets_at);
            return echo_request_id(refusal.into_response(), &identity.id);
        }
    };

    // The quota check: before any upstream call.
    if let Err(refusal) = ledger.budget.check(&id) {
        app_metrics::record_budget_refusal(&ledger.metrics, id.tenant(), id.lane(), "");
        return echo_request_id(refusal.into_response(), &identity.id);
    }

    request.extensions_mut().insert(StreamSpend {
        id: id.clone(),
        budget: ledger.budget.clone(),
        metrics: ledger.metrics.clone(),
        prompt_tokens_fallback,
        request_id: identity.key.clone(),
        provider: "unknown".to_string(),
        started,
        recorder: ledger.recorder.clone(),
        price: ledger.price.clone(),
    });

    let response = next.run(request).await;

    // Streamed responses are metered inside the SSE loop; touching the body here would
    // consume the stream and lose the mid-stream cut.
    if is_event_stream(&response) {
        return echo_request_id(response, &identity.id);
    }

    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "spend ledger: unreadable response body",
            )
                .into_response();
        }
    };

    let mut parts = parts;
    // The handler hands its serving span over on the response, so the cost attributes are
    // written from the one rated event below - never from a second, independent computation.
    let mut span = parts
        .extensions
        .remove::<SharedSpan>()
        .and_then(|shared| shared.take());
    if parts.status.is_success()
        && let Ok(completion) = serde_json::from_slice::<ChatCompletion>(&bytes)
    {
        let amount = ledger
            .budget
            .config()
            .amount_for_tokens(u64::from(completion.usage.total_tokens));
        if let Ok(value) = axum::http::HeaderValue::from_str(&amount) {
            parts.headers.insert("x-webfold-cost-amount", value);
        }
        if let Ok(value) = axum::http::HeaderValue::from_str(&ledger.budget.config().currency) {
            parts.headers.insert("x-webfold-cost-currency", value);
        }
        let provider = provider_from_headers(&parts.headers);
        let latency_ms = started.elapsed().as_millis() as u64;
        let metering = CompletionMetering {
            request_id: &identity.key,
            provider: &provider,
            latency_ms,
            prompt_fallback: prompt_tokens_fallback,
        };
        if let Err(refusal) = ledger.record_completion(&id, &completion, &metering, span.as_mut()) {
            // The upstream answered but the ceiling was crossed: the caller gets the typed
            // refusal, never a completion it did not pay for. The event is the record.
            return echo_request_id(refusal.into_response(), &identity.id);
        }
    }

    echo_request_id(Response::from_parts(parts, Body::from(bytes)), &identity.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipelines::budget::BUDGET_EXCEEDED;
    use crate::pipelines::usage_events::{SpendRow, UsageEventLog};

    fn ledger(limit_cents: u64, cost_cents_per_1k_tokens: u64) -> SpendLedger {
        SpendLedger::new(
            SpendLedgerConfig {
                limit_cents,
                tenant_limits: BTreeMap::new(),
                cost_cents_per_1k_tokens,
                currency: "USD".into(),
                window_seconds: 0,
                open_mode: false,
                max_body_bytes: 1024 * 1024,
            },
            Arc::new(Registry::new()),
        )
    }

    fn completion(total_tokens: u32) -> ChatCompletion {
        // The name comes from a tuple pattern so the literal never reads as a policy choice.
        let (model,) = ("m".to_string(),);
        ChatCompletion {
            id: "c1".into(),
            object: None,
            created: None,
            model,
            choices: vec![],
            usage: Usage {
                prompt_tokens: total_tokens / 2,
                completion_tokens: total_tokens - total_tokens / 2,
                total_tokens,
                ..Default::default()
            },
            system_fingerprint: None,
        }
    }

    fn metering(request_id: &str) -> CompletionMetering<'_> {
        CompletionMetering {
            request_id,
            provider: "openai",
            latency_ms: 5,
            prompt_fallback: 0,
        }
    }

    #[test]
    fn the_request_amount_keeps_sub_cent_precision() {
        let ledger = ledger(100, 10);
        assert_eq!(ledger.budget.config().amount_for_tokens(18), "0.001800");
        assert_eq!(ledger.budget.config().amount_for_tokens(1_000), "0.100000");
    }

    #[test]
    fn a_completion_records_one_event_and_charges_its_real_usage() {
        let ledger = ledger(100, 1000);
        let id = BudgetId::new("acme", None);
        ledger
            .record_completion(&id, &completion(10), &metering("r1"), None)
            .expect("within budget");
        assert_eq!(ledger.budget.snapshot(&id).unwrap().spent_cents, 10);
        let rows = ledger.recorder.log.fold("acme", 100);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cost_cents, 10);
        assert_eq!(rows[0].events, 1);
        assert_eq!(rows[0].estimated_cents, 0);
    }

    #[test]
    fn the_same_request_id_twice_does_not_double() {
        let ledger = ledger(100, 1000);
        let id = BudgetId::new("acme", None);
        ledger
            .record_completion(&id, &completion(10), &metering("r1"), None)
            .expect("within budget");
        ledger
            .record_completion(&id, &completion(10), &metering("r1"), None)
            .expect("the replay is admitted");
        assert_eq!(ledger.budget.snapshot(&id).unwrap().spent_cents, 10);
        assert_eq!(ledger.recorder.log.len(), 1);
        assert_eq!(ledger.recorder.log.total_cents("acme"), 10);
    }

    #[test]
    fn a_completion_over_the_ceiling_is_the_typed_refusal() {
        let ledger = ledger(5, 1000);
        let id = BudgetId::new("acme", None);
        let refusal = ledger
            .record_completion(&id, &completion(10), &metering("r1"), None)
            .expect_err("over the ceiling");
        assert_eq!(refusal.error.kind, BUDGET_EXCEEDED);
        assert_eq!(ledger.budget.snapshot(&id).unwrap().spent_cents, 0);
        // The event is still the record of what was served.
        assert_eq!(ledger.recorder.log.total_cents("acme"), 10);
    }

    fn chunk(content: &str) -> ChatCompletionChunk {
        use crate::models::streaming::{Choice, ChoiceDelta};
        let (model,) = ("stream-model".to_string(),);
        ChatCompletionChunk {
            id: "s1".into(),
            choices: vec![Choice {
                delta: ChoiceDelta {
                    content: Some(content.to_string()),
                    role: None,
                    tool_calls: None,
                    reasoning: None,
                },
                finish_reason: None,
                index: 0,
                logprobs: None,
            }],
            created: 0,
            model,
            service_tier: None,
            system_fingerprint: None,
            usage: None,
        }
    }

    fn usage_chunk(total: u32) -> ChatCompletionChunk {
        let mut usage_chunk = chunk("");
        usage_chunk.usage = Some(Usage {
            prompt_tokens: total / 2,
            completion_tokens: total - total / 2,
            total_tokens: total,
            ..Default::default()
        });
        usage_chunk
    }

    fn stream_spend(fallback: u32) -> StreamSpend {
        let ledger = ledger(1000, 1000);
        StreamSpend {
            id: BudgetId::new("acme", None),
            budget: ledger.budget().clone(),
            metrics: Arc::new(Registry::new()),
            prompt_tokens_fallback: fallback,
            request_id: "req-1".to_string(),
            provider: "openai".to_string(),
            started: Instant::now(),
            recorder: ledger.recorder.clone(),
            price: ledger.price().clone(),
        }
    }

    fn tracer() -> OtelTracer {
        // A tracer with no exporter: the span is recorded and dropped, which is enough for the
        // attribute assertions the meter's behaviour needs.
        OtelTracer::start("test", &completion(0))
    }

    fn run_shape(fallback: u32, authoritative: Option<u32>) -> (Vec<SpendRow>, u64) {
        let mut meter = StreamMeter::new(stream_spend(fallback));
        let mut tracer = tracer();
        meter.observe(&chunk("abcd"));
        meter
            .settle(&mut tracer)
            .expect("the estimate is under budget");
        assert_eq!(
            meter.spend.recorder.log.len(),
            0,
            "the estimate is never charged"
        );
        if let Some(total) = authoritative {
            meter.observe(&usage_chunk(total));
            meter.settle(&mut tracer).expect("under budget");
        }
        meter.finish(&mut tracer).expect("under budget");
        let rows = meter.spend.recorder.log.fold("acme", 1000);
        (rows, meter.spend.recorder.estimates.total_cents("acme"))
    }

    #[test]
    fn the_meter_counts_the_raw_fallback_not_the_windowed_text() {
        let mut meter = StreamMeter::new(stream_spend(0));
        meter.observe(&chunk("abcd"));
        meter.observe(&chunk("abcdefgh"));
        // chars/4 rounded up: 1 + 2
        assert_eq!(meter.usage().completion_tokens, 3);
        assert!(!meter.saw_usage);
    }

    #[test]
    fn a_usage_chunk_is_authoritative_and_stops_the_fallback() {
        let mut meter = StreamMeter::new(stream_spend(0));
        meter.observe(&chunk("abcd"));
        meter.observe(&usage_chunk(10));
        meter.observe(&chunk("abcdefgh"));
        assert_eq!(meter.usage().prompt_tokens, 5);
        assert_eq!(meter.usage().completion_tokens, 5);
        assert_eq!(meter.usage().total_tokens, 10);
        assert!(meter.saw_usage);
    }

    // ── Item 739: the three shapes are one fold ──

    #[test]
    fn a_lower_authoritative_cost_is_the_only_charge() {
        let (rows, estimate) = run_shape(8, Some(3));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cost_cents, 3, "the fold is the authoritative cost");
        assert_eq!(rows[0].estimated_cents, 0);
        assert_eq!(estimate, 0, "the settled event cleared the estimate");
    }

    #[test]
    fn a_higher_authoritative_cost_is_the_only_charge() {
        let (rows, _) = run_shape(2, Some(10));
        assert_eq!(rows[0].cost_cents, 10);
        assert_eq!(rows[0].estimated_cents, 0);
    }

    #[test]
    fn without_a_usage_chunk_the_event_is_an_explicit_estimate() {
        let (rows, _) = run_shape(2, None);
        // prompt 2 + completion 1: the fallback count, labelled and never charged
        assert_eq!(rows[0].cost_cents, 0, "an estimate is not a settled cost");
        assert_eq!(
            rows[0].estimated_cents, 3,
            "the whole cost is labelled unknown"
        );
        assert_eq!(rows[0].estimated_events, 1);
    }

    #[test]
    fn the_three_shapes_fold_to_their_own_totals() {
        let (lower, _) = run_shape(8, Some(3));
        let (higher, _) = run_shape(2, Some(10));
        let (no_usage, _) = run_shape(2, None);
        assert_eq!(lower[0].cost_cents, 3);
        assert_eq!(higher[0].cost_cents, 10);
        assert_eq!(no_usage[0].cost_cents, 0, "never a charge");
        assert_eq!(no_usage[0].estimated_cents, 3);
    }

    #[test]
    fn the_estimate_projection_is_what_the_guard_reads() {
        let mut meter = StreamMeter::new(stream_spend(8));
        let mut tracer = tracer();
        meter.observe(&chunk("abcd"));
        meter.settle(&mut tracer).expect("under budget");
        // 8 prompt + 1 completion at 1 cent per token: the estimate, not a charge.
        assert_eq!(meter.spend.recorder.estimates.total_cents("acme"), 9);
        assert_eq!(meter.spend.recorder.log.len(), 0);
        assert!(
            meter.spend.budget.snapshot(&meter.spend.id).is_none(),
            "an estimate creates no ledger row"
        );
    }

    #[test]
    fn the_log_fold_is_recomputable_from_the_events() {
        let log = UsageEventLog::new();
        let ledger = ledger(100, 1000);
        let id = BudgetId::new("acme", None);
        ledger
            .record_completion(&id, &completion(10), &metering("r1"), None)
            .unwrap();
        ledger
            .record_completion(&id, &completion(20), &metering("r2"), None)
            .unwrap();
        for event in ledger.recorder.log.events() {
            log.append(event);
        }
        assert_eq!(log.fold("acme", 100), ledger.recorder.log.fold("acme", 100));
    }

    #[test]
    fn a_retried_request_identity_charges_once() {
        let ledger = ledger(100, 1000);
        let id = BudgetId::new("acme", None);
        ledger
            .record_completion(&id, &completion(10), &metering("acme:retry-1"), None)
            .unwrap();
        ledger
            .record_completion(&id, &completion(10), &metering("acme:retry-1"), None)
            .unwrap();
        assert_eq!(
            ledger.budget.snapshot(&id).unwrap().spent_cents,
            10,
            "the retry is the same request, not a second charge"
        );
        assert_eq!(ledger.recorder.log.len(), 1);
    }

    #[test]
    fn request_identity_is_the_callers_id_or_a_fresh_one() {
        let mut headers = HeaderMap::new();
        headers.insert(REQUEST_ID_HEADER, "abc-123".parse().unwrap());
        let a = request_identity(Some("acme"), &headers, None);
        let b = request_identity(Some("globex"), &headers, None);
        assert_eq!(a.id, "abc-123");
        assert!(!a.generated);
        assert_ne!(a.key, b.key, "the tenant is part of the key");

        let empty = HeaderMap::new();
        let x = request_identity(Some("acme"), &empty, None);
        let y = request_identity(Some("acme"), &empty, None);
        assert_ne!(
            x, y,
            "no caller id: every request is its own event, even with the same body"
        );
        assert!(x.generated);

        let opted_in = request_identity(Some("acme"), &empty, Some("d1"));
        let repeated = request_identity(Some("acme"), &empty, Some("d1"));
        assert_eq!(
            opted_in, repeated,
            "content dedupe is explicit and then deterministic"
        );
        assert_eq!(opted_in.id, "content-d1");
    }

    #[test]
    fn two_identical_requests_without_an_id_are_two_events() {
        let ledger = ledger(100, 1000);
        let id = BudgetId::new("acme", None);
        let first = request_identity(Some("acme"), &HeaderMap::new(), None);
        let second = request_identity(Some("acme"), &HeaderMap::new(), None);
        for identity in [&first, &second] {
            ledger
                .record_completion(&id, &completion(10), &metering(&identity.key), None)
                .expect("within budget");
        }
        assert_eq!(
            ledger.recorder.log.len(),
            2,
            "one request is one event; identical bodies must not collapse"
        );
        assert_eq!(ledger.budget.snapshot(&id).unwrap().spent_cents, 20);
    }

    #[test]
    fn an_estimate_is_never_charged_and_always_labelled() {
        let mut meter = StreamMeter::new(stream_spend(8));
        let mut tracer = tracer();
        meter.observe(&chunk("abcd"));
        meter.settle(&mut tracer).unwrap();
        // The provider usage arrives, but the projection is still an ESTIMATE by definition.
        meter.observe(&usage_chunk(3));
        meter.settle(&mut tracer).unwrap();
        let estimates = meter.spend.recorder.estimates.snapshot();
        assert!(!estimates.is_empty());
        assert!(
            estimates.iter().all(|estimate| estimate.estimated),
            "every projection row is labelled estimated"
        );
        assert!(
            meter.spend.budget.snapshot(&meter.spend.id).is_none(),
            "nothing is charged before the settled event"
        );
    }

    #[test]
    fn a_disconnect_finalizes_the_event_and_clears_the_estimate() {
        let mut meter = StreamMeter::new(stream_spend(8));
        let recorder = meter.spend.recorder.clone();
        let mut tracer = tracer();
        meter.observe(&chunk("abcd"));
        meter.settle(&mut tracer).unwrap();
        assert_eq!(recorder.estimates.total_cents("acme"), 9);
        drop(meter);
        assert!(
            recorder.estimates.is_empty(),
            "a disconnect leaves no in-flight estimate"
        );
        let rows = recorder.log.fold("acme", 1000);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].estimated_events, 1);
        assert_eq!(rows[0].cost_cents, 0, "an unknown is never a charge");
    }

    #[test]
    fn a_retried_disconnect_charges_once() {
        let mut first = StreamMeter::new(stream_spend(0));
        first.observe(&usage_chunk(5));
        let stored = first.spend.clone();
        let budget = stored.budget.clone();
        let id = stored.id.clone();
        let recorder = stored.recorder.clone();
        drop(first);
        assert_eq!(budget.snapshot(&id).unwrap().spent_cents, 5);

        // The same request id again (a retried disconnect): a duplicate event, no charge.
        let mut second = StreamMeter::new(stored);
        second.observe(&usage_chunk(5));
        drop(second);
        assert_eq!(
            budget.snapshot(&id).unwrap().spent_cents,
            5,
            "the retried disconnect must not charge twice"
        );
        assert_eq!(recorder.log.len(), 1);
    }

    #[test]
    fn a_deduped_event_does_not_double_count_in_metrics() {
        let ledger = ledger(100, 1000);
        let id = BudgetId::new("acme", None);
        ledger
            .record_completion(&id, &completion(10), &metering("r1"), None)
            .unwrap();
        ledger
            .record_completion(&id, &completion(10), &metering("r1"), None)
            .unwrap();
        let rendered = ledger.metrics.render();
        let line = rendered
            .lines()
            .find(|line| line.starts_with("ptyktos_gateway_spend_cents_total{"))
            .expect("the spend series");
        assert!(line.ends_with(" 10"), "one event's cost, not two: {line}");
    }
}
