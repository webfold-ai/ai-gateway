//! Policy/spend gating via `telos-client` — real Cedar + GoRules ZEN evaluation, using
//! margin's own ruleset (`policies/cedar/margin.cedar` + its ZEN spend bands) when
//! `margin_repo_root` is configured. Applied as router-wide middleware so it gates every
//! plugin's route uniformly (`ModelRouter`, `SwitchyardRouter`, whatever else), not just one.
//!
//! What this does NOT do yet, deliberately: `estimated_cost_worst_case` is the configured
//! `max_cost_usd_per_request` ceiling, not a computed per-request token cost — ai-gateway has
//! no per-token pricing table wired in yet, and inventing one would be a guess, not a real
//! number. The P&L-gate-specific `ActionProposal` fields (profit/loss/reserve/attribution) use
//! the same always-satisfying defaults `telos_policy::ActionProposal::zero_cost` documents for
//! "callers with no real money/P&L concept" — the real enforcement lever here is the ZEN layer's
//! per-`purpose` spend-band cap, evaluated against the real configured ceiling. Decision receipts
//! are not persisted (`TelosEngine::persist_receipt` needs a `memoryfold::RoomStore`, a separate
//! integration) — denials/allows are logged via `tracing` instead.

use axum::{
    body::Body,
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use telos_client::{
    TelosActionProposal, TelosAgentContext, TelosCapability, TelosDec, TelosEngine,
};

#[derive(Debug, Clone)]
pub struct TelosGateConfig {
    /// Root of the margin checkout (containing `policies/cedar/margin.cedar`) — omit to fall
    /// back to Telos's bundled permit-by-default rulesets instead of margin's money domain.
    pub margin_repo_root: Option<std::path::PathBuf>,
    /// The ZEN spend band this pipeline's traffic is billed under.
    pub purpose: String,
    /// Real per-request worst-case dollar ceiling, checked against `purpose`'s ZEN spend band.
    pub max_cost_usd_per_request: String,
    pub tenant_id: String,
}

pub fn build_engine(config: &TelosGateConfig) -> Result<TelosEngine, String> {
    match &config.margin_repo_root {
        Some(root) => TelosEngine::from_repo(root),
        None => TelosEngine::with_default_rulesets(),
    }
}

fn proposal_for(config: &TelosGateConfig) -> Result<TelosActionProposal, String> {
    let ceiling = TelosDec::from_strict(&config.max_cost_usd_per_request).map_err(|e| {
        format!(
            "invalid max_cost_usd_per_request `{}`: {e:?}",
            config.max_cost_usd_per_request
        )
    })?;
    Ok(TelosActionProposal {
        capability: TelosCapability {
            name: "ai_gateway.completion".to_string(),
            side_effects: vec!["external_api_call".to_string(), "spend".to_string()],
            max_unit_cost: ceiling.clone(),
        },
        purpose: config.purpose.clone(),
        estimated_cost_worst_case: ceiling,
        // P&L-gate fields: always-satisfying, same shape `ActionProposal::zero_cost` documents
        // for callers with no real P&L concept — the real check is the ZEN layer above.
        lower_bound_profit: TelosDec::from_strict("0.01").unwrap_or_else(|_| TelosDec::from("0")),
        maximum_loss: TelosDec::from("0"),
        protected_reserve: TelosDec::from("0"),
        worst_case_cash_after: TelosDec::from("0"),
        attribution_method: "ai-gateway-request".to_string(),
        has_stop_conditions: true,
        has_rollback: true,
        counterparty_screened: true,
        evidence_ids: vec!["ai-gateway".to_string()],
    })
}

/// Axum middleware: runs `TelosEngine::gate` before the wrapped router, denying with 403 and the
/// policy's own reason string on refusal. Does not inspect or alter the request body.
pub async fn telos_gate_middleware(
    engine: Arc<TelosEngine>,
    config: Arc<TelosGateConfig>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let proposal = match proposal_for(&config) {
        Ok(proposal) => proposal,
        Err(reason) => {
            tracing::error!("telos gate misconfigured: {reason}");
            return (StatusCode::INTERNAL_SERVER_ERROR, reason).into_response();
        }
    };
    let agent = TelosAgentContext::no_budget(config.tenant_id.clone());

    // `TelosEngine::gate` evaluates a GoRules ZEN decision graph. Its expression
    // evaluator (`zen_expression`/`zen_types`) is `Rc`/`RefCell`/`OnceCell`-based —
    // single-threaded by design, not `Send` — so the future this produces can't be
    // `.await`ed inline inside an axum `from_fn` middleware, which tokio's
    // multi-threaded runtime requires to be `Send`. Drive it to completion on its
    // own blocking OS thread instead: nothing `!Send` needs to cross back out, only
    // the plain, Send-safe `Decision` result does.
    let decision = match tokio::task::spawn_blocking(move || {
        futures::executor::block_on(engine.gate(&agent, &proposal))
    })
    .await
    {
        Ok(decision) => decision,
        Err(join_err) => {
            tracing::error!("telos gate evaluation panicked: {join_err}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "telos gate evaluation failed".to_string(),
            )
                .into_response();
        }
    };
    if !decision.allowed {
        tracing::warn!(
            layer = ?decision.layer,
            reason = %decision.reason,
            purpose = %config.purpose,
            "telos gate denied request"
        );
        return (StatusCode::FORBIDDEN, decision.reason).into_response();
    }

    next.run(request).await
}
