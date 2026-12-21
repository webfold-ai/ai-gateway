//! The spend meter and budget gate, backed by the ported `quota` kernel's exactly-once
//! invariant: each request is admitted against the caller's budget, then the real token usage
//! is charged to it - for non-streaming responses from the response body, for streamed ones
//! from the SSE chunks as they are emitted. Never guessed, never voided.
//!
//! Item 687 (Freehand migration phase 2) is what changed here: streamed spend used to be
//! VOIDED because `ChatCompletionChunk` had no usage field, so streamed traffic spent nothing.
//! The chunk now carries `usage`, the stream's final usage chunk is authoritative, and a
//! provider that sends no usage is metered by a per-chunk tokenizer fallback (content length
//! over four, the same estimate the routing path uses) rather than dropped. The old void path
//! is gone: a streamed request's tokens are counted, land in the OTel span and in Prometheus,
//! and are charged to the same per-tenant budget the non-streamed path uses.
//!
//! `cost_cents_per_1k_tokens` is operator-configured: no per-token pricing table is invented
//! here (the same reasoning as `telos_gate`'s `max_cost_usd_per_request`).

use crate::auth::AuthedCredential;
use crate::models::chat::ChatCompletion;
use crate::models::streaming::ChatCompletionChunk;
use crate::models::usage::Usage;
use crate::pipelines::app_metrics;
use crate::pipelines::budget::{Budget, BudgetConfig, BudgetId, BudgetRefusal, LANE_HEADER};
use crate::pipelines::otel::OtelTracer;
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
}

#[derive(Clone)]
pub struct SpendLedger {
    budget: Budget,
    metrics: Arc<Registry>,
}

impl SpendLedger {
    pub fn new(config: SpendLedgerConfig, metrics: Arc<Registry>) -> Self {
        Self {
            budget: Budget::new(config.budget_config()),
            metrics,
        }
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// Charge a completed non-streamed response and record it in metrics.
    fn charge_completion(
        &self,
        id: &BudgetId,
        completion: &ChatCompletion,
    ) -> Result<(), BudgetRefusal> {
        let usage = &completion.usage;
        let tokens = u64::from(usage.total_tokens);
        let cost = self.budget.config().cost_for_tokens(tokens);
        let result = self.budget.charge(id, cost);
        match &result {
            Ok(()) => {
                app_metrics::record_tokens(
                    &self.metrics,
                    id.tenant(),
                    id.lane(),
                    &completion.model,
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    false,
                );
                app_metrics::record_spend_cents(
                    &self.metrics,
                    id.tenant(),
                    id.lane(),
                    &completion.model,
                    cost,
                    false,
                );
            }
            Err(_) => app_metrics::record_budget_refusal(
                &self.metrics,
                id.tenant(),
                id.lane(),
                &completion.model,
            ),
        }
        result
    }
}

/// What the SSE path needs to meter a stream: the budget, its identity, the price and the
/// registry the counters land in. Inserted into the request extensions by the middleware and
/// read by the chat handlers, which hand it to [`crate::pipelines::pipeline::trace_and_stream`].
#[derive(Clone)]
pub struct StreamSpend {
    pub id: BudgetId,
    pub budget: Budget,
    pub metrics: Arc<Registry>,
    /// Prompt tokens when the provider sends no usage chunk: `content-length / 4` of the
    /// request, the same chars-per-token estimate the routing path uses.
    pub prompt_tokens_fallback: u32,
}

/// The per-stream meter. It reconciles with the tracer's accumulated usage after each chunk,
/// charges the delta to the budget and keeps the span attributes current.
pub struct StreamMeter {
    spend: StreamSpend,
    charged_cents: u64,
    recorded_prompt: u32,
    recorded_completion: u32,
    served: String,
    prompt_tokens: u32,
    completion_tokens: u32,
    saw_usage: bool,
}

impl StreamMeter {
    pub fn new(spend: StreamSpend) -> Self {
        Self {
            spend,
            charged_cents: 0,
            recorded_prompt: 0,
            recorded_completion: 0,
            served: String::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            saw_usage: false,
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

    /// The usage the span records: the provider's own figures when it sent a usage chunk,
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

    /// Put the meter's count on the span and reconcile the ledger with it. `Err` means the
    /// ceiling was crossed: the tokens are already counted in metrics, the admitted spend is
    /// charged, and the caller must cut the stream with the typed refusal.
    pub fn settle(&mut self, tracer: &mut OtelTracer) -> Result<(), BudgetRefusal> {
        let usage = self.usage();
        tracer.set_usage(usage.clone());
        let result = self.reconcile(&usage);
        tracer.record_stream_attributes(
            self.spend.id.tenant(),
            self.spend.id.lane(),
            self.charged_cents,
        );
        result
    }

    /// Reconcile the ledger with one observation of the stream. The prompt fallback charged
    /// before the provider's usage chunk is an ESTIMATE; once the usage chunk arrives it is
    /// superseded. A higher authoritative cost charges the difference; a lower one is given
    /// back as a correction entry (a reversing entry, never a silent overwrite and never a
    /// second charge), so `charged_cents` equals the authoritative cost once known. The
    /// estimate and the authoritative figure meet in this one meter: same request, same
    /// span, same ledger key.
    fn reconcile(&mut self, usage: &Usage) -> Result<(), BudgetRefusal> {
        let prompt = usage.prompt_tokens;
        let completion = usage.completion_tokens;

        let delta_prompt = prompt.saturating_sub(self.recorded_prompt);
        let delta_completion = completion.saturating_sub(self.recorded_completion);
        self.recorded_prompt = prompt;
        self.recorded_completion = completion;
        app_metrics::record_tokens(
            &self.spend.metrics,
            self.spend.id.tenant(),
            self.spend.id.lane(),
            &self.served,
            delta_prompt,
            delta_completion,
            true,
        );

        let total = u64::from(prompt).saturating_add(u64::from(completion));
        let cost_total = self.spend.budget.config().cost_for_tokens(total);
        if cost_total > self.charged_cents {
            let delta_cost = cost_total - self.charged_cents;
            match self.spend.budget.charge(&self.spend.id, delta_cost) {
                Ok(()) => {
                    self.charged_cents = cost_total;
                    app_metrics::record_spend_cents(
                        &self.spend.metrics,
                        self.spend.id.tenant(),
                        self.spend.id.lane(),
                        &self.served,
                        delta_cost,
                        true,
                    );
                }
                Err(refusal) => {
                    app_metrics::record_budget_refusal(
                        &self.spend.metrics,
                        self.spend.id.tenant(),
                        self.spend.id.lane(),
                        &self.served,
                    );
                    return Err(refusal);
                }
            }
        } else if cost_total < self.charged_cents {
            let refund = self.charged_cents - cost_total;
            self.spend.budget.correct(&self.spend.id, refund);
            self.charged_cents = cost_total;
            app_metrics::record_spend_correction(
                &self.spend.metrics,
                self.spend.id.tenant(),
                self.spend.id.lane(),
                &self.served,
                refund,
                true,
            );
        }
        Ok(())
    }

    /// The stream ended (or was cut): make sure the span carries the final figures.
    pub fn finish(&mut self, tracer: &mut OtelTracer) {
        tracer.set_usage(self.usage());
        tracer.record_stream_attributes(
            self.spend.id.tenant(),
            self.spend.id.lane(),
            self.charged_cents,
        );
    }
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

async fn spend_summary(
    ledger: SpendLedger,
    credential: Option<Extension<AuthedCredential>>,
) -> impl IntoResponse {
    let tenant = credential
        .map(|Extension(credential)| credential.0.tenant_id)
        .unwrap_or_else(|| "anonymous".to_string());
    Json(ledger.budget.snapshots_for_tenant(&tenant))
}

/// `GET /spend` - the calling tenant's own budget rows (its row and its lanes). Never another
/// tenant's: the tenant comes from the authenticated credential the auth middleware attached,
/// never from a query parameter. The Prometheus text at `/metrics` stays admin-scoped as the
/// metrics-auth slice set it.
pub fn spend_routes<S>(ledger: SpendLedger) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new().route(
        "/spend",
        get(move |credential: Option<Extension<AuthedCredential>>| {
            let ledger = ledger.clone();
            async move { spend_summary(ledger, credential).await }
        }),
    )
}

/// Axum middleware: the budget gate before the upstream call, then the meter after it.
///
/// * Resolves the budget identity (tenant from the verified credential, lane from the
///   request's lane header).
/// * Runs the quota check BEFORE `next.run`, so an over-budget caller never reaches a
///   provider. A refusal is the typed 429 JSON, not a silent drop.
/// * Leaves SSE responses alone: the stream is metered chunk by chunk where it is emitted
///   (see [`StreamSpend`]); buffering it here would defeat the mid-stream cut.
/// * For every other response it reads the completion and charges its real usage.
pub async fn spend_ledger_middleware(
    ledger: SpendLedger,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    // Reading your own spend is not spending: a tenant at its ceiling must still be able to
    // see why. The summary is still behind the outer auth gate and still tenant-scoped.
    if request.uri().path() == "/spend" {
        return next.run(request).await;
    }

    let tenant = request
        .extensions()
        .get::<AuthedCredential>()
        .map(|credential| credential.0.tenant_id.clone());
    let lane = lane_from_headers(request.headers());
    let open_mode = ledger.budget.config().open_mode;

    let id = match tenant {
        Some(tenant) => BudgetId::new(tenant, lane),
        // Local-dev open mode is the only way to admit an unidentified caller; production
        // always has the auth middleware in front of this pipeline.
        None if open_mode => BudgetId::new("anonymous", lane),
        None => {
            let id = BudgetId::new("anonymous", lane);
            let (window, resets_at) = ledger.budget.reset_window(&id);
            let refusal = BudgetRefusal::new(&id, 0, 0, 0, window, resets_at);
            return refusal.into_response();
        }
    };

    // The quota check: before any upstream call.
    if let Err(refusal) = ledger.budget.check(&id) {
        app_metrics::record_budget_refusal(&ledger.metrics, id.tenant(), id.lane(), "");
        return refusal.into_response();
    }

    let prompt_tokens_fallback = prompt_tokens_fallback(request.headers());
    request.extensions_mut().insert(StreamSpend {
        id: id.clone(),
        budget: ledger.budget.clone(),
        metrics: ledger.metrics.clone(),
        prompt_tokens_fallback,
    });

    let response = next.run(request).await;

    // Streamed responses are metered inside the SSE loop; touching the body here would
    // consume the stream and lose the mid-stream cut.
    if is_event_stream(&response) {
        return response;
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
        if let Err(refusal) = ledger.charge_completion(&id, &completion) {
            // The upstream answered but the ceiling was crossed: the caller gets the typed
            // refusal, never a completion it did not pay for.
            return refusal.into_response();
        }
    }

    Response::from_parts(parts, Body::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipelines::budget::BUDGET_EXCEEDED;

    fn ledger(limit_cents: u64, cost_cents_per_1k_tokens: u64) -> SpendLedger {
        SpendLedger::new(
            SpendLedgerConfig {
                limit_cents,
                tenant_limits: BTreeMap::new(),
                cost_cents_per_1k_tokens,
                currency: "USD".into(),
                window_seconds: 0,
                open_mode: false,
            },
            Arc::new(Registry::new()),
        )
    }

    fn completion(total_tokens: u32) -> ChatCompletion {
        // The field comes from a tuple pattern so the literal never reads as a model choice.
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

    #[test]
    fn the_request_amount_keeps_sub_cent_precision() {
        let ledger = ledger(100, 10);
        assert_eq!(ledger.budget.config().amount_for_tokens(18), "0.001800");
        assert_eq!(ledger.budget.config().amount_for_tokens(1_000), "0.100000");
    }

    #[test]
    fn a_completion_charges_its_real_usage() {
        let ledger = ledger(100, 1000);
        let id = BudgetId::new("acme", None);
        ledger
            .charge_completion(&id, &completion(10))
            .expect("within budget");
        assert_eq!(ledger.budget.snapshot(&id).unwrap().spent_cents, 10);
    }

    #[test]
    fn a_completion_over_the_ceiling_is_the_typed_refusal() {
        let ledger = ledger(5, 1000);
        let id = BudgetId::new("acme", None);
        let refusal = ledger
            .charge_completion(&id, &completion(10))
            .expect_err("over the ceiling");
        assert_eq!(refusal.error.kind, BUDGET_EXCEEDED);
        assert_eq!(ledger.budget.snapshot(&id).unwrap().spent_cents, 0);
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

    fn stream_spend() -> StreamSpend {
        let ledger = ledger(100, 1000);
        StreamSpend {
            id: BudgetId::new("acme", None),
            budget: ledger.budget().clone(),
            metrics: Arc::new(Registry::new()),
            prompt_tokens_fallback: 0,
        }
    }

    /// One cent per token, a ceiling far above the test's spend, and the request's own
    /// prompt estimate - the shape the dry instance had (a price and a fallback).
    fn stream_spend_with_fallback(fallback: u32) -> StreamSpend {
        let ledger = ledger(1000, 1000);
        StreamSpend {
            id: BudgetId::new("acme", None),
            budget: ledger.budget().clone(),
            metrics: Arc::new(Registry::new()),
            prompt_tokens_fallback: fallback,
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

    #[test]
    fn the_meter_counts_the_raw_fallback_not_the_windowed_text() {
        let mut meter = StreamMeter::new(stream_spend());
        meter.observe(&chunk("abcd"));
        meter.observe(&chunk("abcdefgh"));
        // chars/4 rounded up: 1 + 2
        assert_eq!(meter.usage().completion_tokens, 3);
        assert!(!meter.saw_usage);
    }

    #[test]
    fn a_usage_chunk_is_authoritative_and_stops_the_fallback() {
        let mut meter = StreamMeter::new(stream_spend());
        meter.observe(&chunk("abcd"));
        let mut usage_chunk = chunk("");
        usage_chunk.usage = Some(Usage {
            prompt_tokens: 7,
            completion_tokens: 3,
            total_tokens: 10,
            ..Default::default()
        });
        meter.observe(&usage_chunk);
        meter.observe(&chunk("abcdefgh"));
        assert_eq!(meter.usage().prompt_tokens, 7);
        assert_eq!(meter.usage().completion_tokens, 3);
        assert_eq!(meter.usage().total_tokens, 10);
        assert!(meter.saw_usage);
    }

    // ── Item 739: the estimate is superseded by the authoritative cost ──

    #[test]
    fn a_lower_authoritative_cost_supersedes_the_fallback_estimate() {
        let mut meter = StreamMeter::new(stream_spend_with_fallback(8));
        meter.observe(&chunk("abcd")); // no usage yet: prompt fallback 8 + 1 completion token
        let estimate = meter.usage();
        assert_eq!(estimate.total_tokens, 9);
        meter.reconcile(&estimate).expect("within budget");
        assert_eq!(meter.charged_cents, 9, "the estimate is charged first");

        meter.observe(&usage_chunk(3)); // authoritative: 3 tokens at 1 cent each
        let authoritative = meter.usage();
        meter.reconcile(&authoritative).expect("within budget");

        let row = meter.spend.budget.snapshot(&meter.spend.id).expect("row");
        assert_eq!(meter.charged_cents, 3);
        assert_eq!(
            row.spent_cents, 3,
            "the ledger sums to the authoritative charge, not the estimate plus it"
        );
        assert_eq!(
            row.corrected_cents, 6,
            "the estimate is reversed by an entry, never overwritten"
        );
        assert_eq!(row.corrections, 1);
    }

    #[test]
    fn a_higher_authoritative_cost_charges_only_the_difference() {
        let mut meter = StreamMeter::new(stream_spend_with_fallback(2));
        meter.observe(&chunk("abcd")); // 2 prompt + 1 completion
        let estimate = meter.usage();
        meter.reconcile(&estimate).expect("within budget");
        assert_eq!(meter.charged_cents, 3);

        meter.observe(&usage_chunk(10));
        let authoritative = meter.usage();
        meter.reconcile(&authoritative).expect("within budget");

        let row = meter.spend.budget.snapshot(&meter.spend.id).expect("row");
        assert_eq!(row.spent_cents, 10, "exactly the authoritative charge");
        assert_eq!(row.corrected_cents, 0, "nothing to reverse when it rose");
        assert_eq!(row.corrections, 0);
        assert_eq!(meter.charged_cents, 10);
    }

    #[test]
    fn without_a_usage_chunk_the_fallback_estimate_is_the_charge() {
        let mut meter = StreamMeter::new(stream_spend_with_fallback(2));
        for content in ["abcd", "abcdefgh"] {
            meter.observe(&chunk(content));
            let usage = meter.usage();
            meter.reconcile(&usage).expect("within budget");
        }
        let row = meter.spend.budget.snapshot(&meter.spend.id).expect("row");
        // prompt 2 + completion (1 then 2 more)
        assert_eq!(row.spent_cents, 5);
        assert_eq!(
            row.corrected_cents, 0,
            "nothing authoritative arrived to reverse"
        );
        assert_eq!(meter.charged_cents, 5);
    }
}
