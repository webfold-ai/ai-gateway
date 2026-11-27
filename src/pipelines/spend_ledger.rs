//! Per-pipeline spend observability, backed by the ported `quota` kernel's exactly-once
//! invariant: each request records a pending spend, then admits it against the real token
//! usage the provider's response reports (or voids it on failure) — never both, never neither.
//!
//! Non-streaming responses only. `ChatCompletionChunk` (the SSE path) doesn't carry a `usage`
//! field in this codebase, so a streamed request's pending entry is voided rather than guessed
//! at — under-counting spend for streamed traffic is the honest failure mode here, not a
//! fabricated number. `cost_cents_per_1k_tokens` is operator-configured, the same reasoning as
//! `telos_gate`'s `max_cost_usd_per_request`: no per-token pricing table is wired into
//! ai-gateway yet, so a real number has to come from configuration, not be invented.

use crate::models::chat::ChatCompletion;
use crate::pipelines::quota::{self, Decision, Op, State};
use axum::{
    Json, Router,
    body::Body,
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct SpendLedgerConfig {
    pub limit_cents: u64,
    pub cost_cents_per_1k_tokens: u64,
    pub currency: String,
}

struct LedgerState {
    quota: State,
    requests_admitted: u64,
    requests_denied: u64,
    requests_voided: u64,
}

#[derive(Clone)]
pub struct SpendLedger {
    state: Arc<Mutex<LedgerState>>,
    config: Arc<SpendLedgerConfig>,
}

impl SpendLedger {
    pub fn new(config: SpendLedgerConfig) -> Self {
        let quota = State::new(0, config.limit_cents, 0);
        Self {
            state: Arc::new(Mutex::new(LedgerState {
                quota,
                requests_admitted: 0,
                requests_denied: 0,
                requests_voided: 0,
            })),
            config: Arc::new(config),
        }
    }

    fn cost_for_tokens(&self, total_tokens: u32) -> u64 {
        (u64::from(total_tokens) * self.config.cost_cents_per_1k_tokens) / 1000
    }

    /// Decimal currency amount for one request. The configured price is in cents per 1,000
    /// tokens; keep six decimal places so a small but non-zero request is not rounded to zero.
    fn amount_for_tokens(&self, total_tokens: u32) -> String {
        // `cost_cents_per_1k_tokens` is cents per 1,000 tokens. One cent is
        // 0.01 currency units, so the amount per token is
        // `cost_cents_per_1k_tokens / 100_000` currency units.
        let micros = u64::from(total_tokens) * self.config.cost_cents_per_1k_tokens * 10;
        format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000)
    }
}

#[derive(Serialize)]
struct SpendSummary {
    spent_cents: u64,
    limit_cents: u64,
    pending: u64,
    requests_admitted: u64,
    requests_denied: u64,
    requests_voided: u64,
}

async fn spend_summary(ledger: SpendLedger) -> impl IntoResponse {
    let guard = ledger
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Json(SpendSummary {
        spent_cents: guard.quota.spent,
        limit_cents: guard.quota.limit,
        pending: guard.quota.pending,
        requests_admitted: guard.requests_admitted,
        requests_denied: guard.requests_denied,
        requests_voided: guard.requests_voided,
    })
}

/// `GET /spend` — current ledger state. Generic over the parent router's state `S` (this
/// handler captures `ledger` by closure, not via axum's `State<S>` extractor, so it merges
/// into any `Router<S>` without a `with_state` coercion axum 0.8 doesn't provide).
pub fn spend_routes<S>(ledger: SpendLedger) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new().route(
        "/spend",
        get(move || {
            let ledger = ledger.clone();
            async move { spend_summary(ledger).await }
        }),
    )
}

/// Axum middleware: records a pending spend before the request, then admits it against the
/// real `usage.total_tokens` a non-streaming response reports, or voids it otherwise (a
/// streamed response, a non-2xx response, an unparseable body — anything this pass can't turn
/// into a real cost figure). Never blocks the request either way; this is observability, not
/// enforcement (see `telos_gate` for the enforcement layer).
pub async fn spend_ledger_middleware(
    ledger: SpendLedger,
    request: Request<Body>,
    next: Next,
) -> Response {
    {
        let mut guard = ledger
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (next_state, _decision) = quota::decide(guard.quota, Op::RecordPending, 0);
        guard.quota = next_state;
    }

    let response = next.run(request).await;
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(_) => {
            void_pending(&ledger);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "spend ledger: unreadable response body",
            )
                .into_response();
        }
    };

    let mut parts = parts;
    if parts.status.is_success() {
        if let Ok(completion) = serde_json::from_slice::<ChatCompletion>(&bytes) {
            let cost = ledger.cost_for_tokens(completion.usage.total_tokens);
            let amount = ledger.amount_for_tokens(completion.usage.total_tokens);
            if let Ok(value) = axum::http::HeaderValue::from_str(&amount) {
                parts.headers.insert("x-webfold-cost-amount", value);
            }
            if let Ok(value) = axum::http::HeaderValue::from_str(&ledger.config.currency) {
                parts.headers.insert("x-webfold-cost-currency", value);
            }
            let decision = {
                let mut guard = ledger
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let (next_state, decision) = quota::decide(guard.quota, Op::AdmitSpend, cost);
                guard.quota = next_state;
                decision
            };
            match decision {
                Decision::Admit => {
                    let mut guard = ledger
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.requests_admitted += 1;
                }
                // AdmitSpend's own fail-closed contract leaves `pending` unchanged on deny — the
                // caller (here) is the one responsible for releasing a pending slot it isn't
                // going to retry. Without this, every over-limit response leaks one `pending`
                // forever.
                Decision::Deny { .. } => {
                    {
                        let mut guard = ledger
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.requests_denied += 1;
                    }
                    void_pending(&ledger);
                }
                Decision::Skip => {}
            }
        } else {
            // Streaming response, or a shape this pass doesn't parse — void rather than guess.
            void_pending(&ledger);
        }
    } else {
        void_pending(&ledger);
    }

    Response::from_parts(parts, Body::from(bytes))
}

fn void_pending(ledger: &SpendLedger) {
    let mut guard = ledger
        .state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (next_state, _decision) = quota::decide(guard.quota, Op::VoidSpend, 0);
    guard.quota = next_state;
    guard.requests_voided += 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_amount_keeps_sub_cent_precision() {
        let ledger = SpendLedger::new(SpendLedgerConfig {
            limit_cents: 100,
            cost_cents_per_1k_tokens: 10,
            currency: "USD".into(),
        });
        assert_eq!(ledger.amount_for_tokens(18), "0.001800");
        assert_eq!(ledger.amount_for_tokens(1_000), "0.100000");
    }
}
