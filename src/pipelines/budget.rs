//! The budget contract: per-tenant and per-lane ceilings enforced in the request path.
//!
//! This is the load-bearing meter of the minimal runtime (Freehand migration phase 2, item
//! 687). It wires [`PerTenantQuota`] - the per-tenant view of the `quota` kernel that was
//! previously referenced by `mod.rs` only - into an actual admission decision, and it is the
//! single place that turns a spend into a typed refusal.
//!
//! ## Identity
//!
//! A budget is identified by [`BudgetId`]: the tenant (resolved by the auth middleware from
//! the bearer, or from the platform proxy's verified tenant header) and, when the request
//! carries one, a lane id. The lane id is the `x-webfold-lane` header: the span context has no
//! lane attribute today (the OTel span shape is `gen_ai.*`), so the header is where a calling
//! lane's id rides until one exists. Without it the tenant budget is the only budget, exactly
//! as the item specifies.
//!
//! ## The two budgets
//!
//! When a lane id is present a spend is charged to BOTH the tenant budget and the lane budget,
//! atomically (all-or-nothing across rows, see [`PerTenantQuota::apply_all`]). The lane shares
//! the tenant's ceiling: lanes partition a tenant's spend, they cannot raise it. A lane never
//! gets a larger ceiling than its tenant because there is no lane ceiling in the config.
//!
//! ## The refusal
//!
//! [`BudgetRefusal`] is the typed JSON refusal (HTTP 429 at the gate, an `error` SSE event
//! mid-stream). It names the budget, its ceiling, what is already spent, the overage and the
//! reset window - the same "refuse with the reason, never a silent drop" shape the telos
//! floors emit. A refusal is never a truncated `200`.
//!
//! ## Configuration and the open mode
//!
//! Ceilings come from the gateway config: [`BudgetConfig::default_limit_cents`] with
//! [`BudgetConfig::tenant_limits`] as per-tenant overrides. A tenant with no override gets the
//! default; a default of `0` is a fail-closed budget (no request can spend), not "unlimited".
//! [`BudgetConfig::open_mode`] is for local development only: it admits requests that carry no
//! tenant at all (there is no auth in front of the router) under the `anonymous` budget. It
//! never bypasses a counted tenant's ceiling.

use crate::pipelines::per_tenant_quota::{PerTenantQuota, QuotaSnapshot};
use crate::pipelines::quota::{Cost, Decision, Op};
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// The header a calling lane's id rides in (see the module docs).
pub const LANE_HEADER: &str = "x-webfold-lane";

/// Unix seconds now. The budget window is wall-clock; tests call the `_at` variants with an
/// explicit clock so a window boundary is deterministic.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Who is spending: a tenant, and optionally one of its lanes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BudgetId {
    tenant: String,
    lane: Option<String>,
}

impl BudgetId {
    pub fn new(tenant: impl Into<String>, lane: Option<String>) -> Self {
        Self {
            tenant: tenant.into(),
            lane: lane.filter(|lane| !lane.is_empty()),
        }
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn lane(&self) -> Option<&str> {
        self.lane.as_deref()
    }

    /// The lane's own ledger key. The tenant key is [`Self::tenant`].
    pub fn lane_key(&self) -> Option<String> {
        self.lane
            .as_ref()
            .map(|lane| format!("{}/{lane}", self.tenant))
    }

    /// Stable, human-facing id used in the refusal body.
    pub fn id_string(&self) -> String {
        match &self.lane {
            Some(lane) => format!("tenant:{}/lane:{lane}", self.tenant),
            None => format!("tenant:{}", self.tenant),
        }
    }
}

/// The configured ceilings and the price of a token.
#[derive(Debug, Clone)]
pub struct BudgetConfig {
    /// Ceiling for a tenant with no override. `0` is fail-closed, not unlimited.
    pub default_limit_cents: u64,
    /// Per-tenant overrides, from the gateway's config file.
    pub tenant_limits: BTreeMap<String, u64>,
    /// Budget window in seconds; `0` means the budget never resets.
    pub window_seconds: u64,
    /// Local-dev only: admit requests that carry no tenant. Never bypasses a counted tenant.
    pub open_mode: bool,
    /// Operator-configured price. No pricing table is invented here.
    pub cost_cents_per_1k_tokens: u64,
    pub currency: String,
}

impl BudgetConfig {
    pub fn limit_for(&self, tenant: &str) -> u64 {
        self.tenant_limits
            .get(tenant)
            .copied()
            .unwrap_or(self.default_limit_cents)
    }

    /// Cents for `tokens`. Integer cents: a price low enough that a request costs less than
    /// one cent rounds to zero (configure a price with usable granularity, or accept that
    /// sub-cent requests are free at this unit).
    pub fn cost_for_tokens(&self, tokens: u64) -> u64 {
        tokens.saturating_mul(self.cost_cents_per_1k_tokens) / 1000
    }

    /// Decimal currency amount for one request, sub-cent precision preserved.
    pub fn amount_for_tokens(&self, tokens: u64) -> String {
        let micros = tokens.saturating_mul(self.cost_cents_per_1k_tokens) * 10;
        format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000)
    }
}

/// The typed refusal: a JSON body with the budget that refused, its ceiling, the spend, the
/// overage and the reset window. `type` is the discriminator (a telos-floor-style typed error).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BudgetRefusal {
    pub error: BudgetRefusalBody,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BudgetRefusalBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub budget_id: String,
    pub ceiling_cents: u64,
    pub spent_cents: u64,
    pub overage_cents: u64,
    pub reset_window_seconds: u64,
    /// Unix seconds when the window resets; `0` when the budget never resets.
    pub resets_at_unix: u64,
}

/// The discriminator value of a budget refusal.
pub const BUDGET_EXCEEDED: &str = "budget_exceeded";

impl BudgetRefusal {
    pub fn new(
        id: &BudgetId,
        ceiling_cents: u64,
        spent_cents: u64,
        overage_cents: u64,
        reset_window_seconds: u64,
        resets_at_unix: u64,
    ) -> Self {
        Self {
            error: BudgetRefusalBody {
                kind: BUDGET_EXCEEDED.to_string(),
                budget_id: id.id_string(),
                ceiling_cents,
                spent_cents,
                overage_cents,
                reset_window_seconds,
                resets_at_unix,
            },
        }
    }
}

impl IntoResponse for BudgetRefusal {
    fn into_response(self) -> Response {
        (StatusCode::TOO_MANY_REQUESTS, Json(self)).into_response()
    }
}

struct Inner {
    config: BudgetConfig,
    ledgers: PerTenantQuota,
    /// Key -> unix seconds the current window started.
    windows: Mutex<BTreeMap<String, u64>>,
}

/// The budget book. Cheap to clone (everything is `Arc`-shared).
#[derive(Clone)]
pub struct Budget {
    inner: Arc<Inner>,
}

impl Budget {
    pub fn new(config: BudgetConfig) -> Self {
        let ledgers = PerTenantQuota::new(config.default_limit_cents);
        Self {
            inner: Arc::new(Inner {
                config,
                ledgers,
                windows: Mutex::new(BTreeMap::new()),
            }),
        }
    }

    pub fn config(&self) -> &BudgetConfig {
        &self.inner.config
    }

    fn keys(&self, id: &BudgetId) -> Vec<(String, u64)> {
        let limit = self.inner.config.limit_for(id.tenant());
        let mut keys = vec![(id.tenant().to_string(), limit)];
        if let Some(lane_key) = id.lane_key() {
            keys.push((lane_key, limit));
        }
        keys
    }

    /// Roll any expired window over before a read or a write. The window starts on first
    /// sight of a budget, so a quiet tenant's window is not running before its first spend.
    fn reset_windows(&self, keys: &[(String, u64)], now: u64) {
        let window = self.inner.config.window_seconds;
        if window == 0 {
            return;
        }
        let mut windows = self.inner.windows.lock().unwrap_or_else(|p| p.into_inner());
        for (key, limit) in keys {
            match windows.get(key) {
                Some(start) if now < start.saturating_add(window) => {}
                Some(_) => {
                    self.inner.ledgers.reset(key, *limit);
                    windows.insert(key.clone(), now);
                }
                None => {
                    windows.insert(key.clone(), now);
                }
            }
        }
    }

    fn resets_at(&self, id: &BudgetId, now: u64) -> u64 {
        if self.inner.config.window_seconds == 0 {
            return 0;
        }
        let windows = self.inner.windows.lock().unwrap_or_else(|p| p.into_inner());
        windows
            .get(id.tenant())
            .map(|start| start.saturating_add(self.inner.config.window_seconds))
            .unwrap_or_else(|| now.saturating_add(self.inner.config.window_seconds))
    }

    /// `(window_seconds, resets_at_unix)` for a budget id at the current clock. Used by a
    /// refusal that has no ledger row yet (an unidentified caller in fail-closed mode).
    pub fn reset_window(&self, id: &BudgetId) -> (u64, u64) {
        (
            self.inner.config.window_seconds,
            self.resets_at(id, now_unix()),
        )
    }

    /// Admit the request only if every governing budget has room left. This is the check the
    /// request path runs BEFORE the upstream call; it never mutates spend.
    pub fn check(&self, id: &BudgetId) -> Result<(), BudgetRefusal> {
        self.check_at(id, now_unix())
    }

    pub fn check_at(&self, id: &BudgetId, now: u64) -> Result<(), BudgetRefusal> {
        let keys = self.keys(id);
        self.reset_windows(&keys, now);
        for (key, limit) in &keys {
            let (spent, ceiling) = match self.inner.ledgers.snapshot(key) {
                Some(row) => (row.quota.spent, row.quota.limit),
                None => (0, *limit),
            };
            if spent >= ceiling {
                return Err(BudgetRefusal::new(
                    id,
                    ceiling,
                    spent,
                    0,
                    self.inner.config.window_seconds,
                    self.resets_at(id, now),
                ));
            }
        }
        Ok(())
    }

    /// Admit `cost` against every governing budget, exactly once. All-or-nothing across the
    /// tenant and lane rows; on denial the pending slots are released and nothing is spent.
    pub fn charge(&self, id: &BudgetId, cost: Cost) -> Result<(), BudgetRefusal> {
        self.charge_at(id, cost, now_unix())
    }

    pub fn charge_at(&self, id: &BudgetId, cost: Cost, now: u64) -> Result<(), BudgetRefusal> {
        let keys = self.keys(id);
        self.reset_windows(&keys, now);
        let rows: Vec<(&str, u64)> = keys.iter().map(|(k, l)| (k.as_str(), *l)).collect();

        if cost == 0 {
            // Still materialise the rows (a first request at a zero price is visible in
            // /spend), without touching spend.
            self.inner.ledgers.apply_all(&rows, Op::Skip, 0);
            return Ok(());
        }

        for (key, _) in &keys {
            self.inner.ledgers.apply(key, Op::RecordPending, 0);
        }
        match self.inner.ledgers.apply_all(&rows, Op::AdmitSpend, cost) {
            Decision::Admit => Ok(()),
            Decision::Deny { overage } => {
                for (key, _) in &keys {
                    self.inner.ledgers.apply(key, Op::VoidSpend, 0);
                }
                let (spent, ceiling) = self
                    .inner
                    .ledgers
                    .snapshot(id.tenant())
                    .map(|row| (row.quota.spent, row.quota.limit))
                    .unwrap_or((0, self.inner.config.limit_for(id.tenant())));
                Err(BudgetRefusal::new(
                    id,
                    ceiling,
                    spent,
                    overage,
                    self.inner.config.window_seconds,
                    self.resets_at(id, now),
                ))
            }
            Decision::Skip => Ok(()),
        }
    }

    /// Apply a correction (a reversing entry) to every governing budget, atomically: the
    /// meter charged an estimate before the provider's usage was known and the usage chunk
    /// turned out to be authoritative and lower, so the difference is given back. This is
    /// never an overwrite of the earlier charge: the row keeps `corrected_cents` and
    /// `corrections` as its own audit trail, and `spent` is admissions minus corrections.
    /// The refund is capped per row at that row's spend, so it can never underflow or take
    /// back another request's spend.
    pub fn correct(&self, id: &BudgetId, amount: Cost) {
        self.correct_at(id, amount, now_unix());
    }

    pub fn correct_at(&self, id: &BudgetId, amount: Cost, now: u64) {
        let keys = self.keys(id);
        self.reset_windows(&keys, now);
        let rows: Vec<(&str, u64)> = keys.iter().map(|(k, l)| (k.as_str(), *l)).collect();
        self.inner
            .ledgers
            .apply_all(&rows, Op::CorrectSpend, amount);
    }

    /// One budget row, for the tenant-scoped `/spend` surface.
    pub fn snapshot(&self, id: &BudgetId) -> Option<QuotaSnapshot> {
        let key = id.lane_key().unwrap_or_else(|| id.tenant().to_string());
        self.inner
            .ledgers
            .snapshot(&key)
            .map(|row| QuotaSnapshot::from((key, row)))
    }

    /// Every budget row belonging to `tenant` (its own row plus its lanes'). Never another
    /// tenant's: the caller of `/spend` is the authenticated tenant.
    pub fn snapshots_for_tenant(&self, tenant: &str) -> Vec<QuotaSnapshot> {
        let prefix = format!("{tenant}/");
        self.inner
            .ledgers
            .snapshot_all()
            .into_iter()
            .filter(|(key, _)| key == tenant || key.starts_with(&prefix))
            .map(QuotaSnapshot::from)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(default_limit_cents: u64) -> BudgetConfig {
        BudgetConfig {
            default_limit_cents,
            tenant_limits: BTreeMap::new(),
            window_seconds: 60,
            open_mode: false,
            cost_cents_per_1k_tokens: 1000, // 1 cent per token: a test-friendly unit
            currency: "USD".to_string(),
        }
    }

    fn tenant(name: &str) -> BudgetId {
        BudgetId::new(name, None)
    }

    #[test]
    fn a_request_under_the_ceiling_passes_and_spends_exactly_the_cost() {
        let budget = Budget::new(config(10));
        let id = tenant("acme");
        budget.check_at(&id, 100).expect("under budget");
        budget.charge_at(&id, 3, 100).expect("admitted");
        let row = budget.snapshot(&id).expect("row exists");
        assert_eq!(row.spent_cents, 3);
        assert_eq!(row.limit_cents, 10);
        assert_eq!(row.admitted, 2, "the op count: RecordPending + AdmitSpend");
    }

    #[test]
    fn an_over_budget_tenant_is_refused_with_the_typed_body_before_any_spend() {
        let budget = Budget::new(config(5));
        let id = tenant("acme");
        budget.charge_at(&id, 5, 100).expect("reaches the ceiling");
        let refusal = budget.check_at(&id, 100).expect_err("over budget");
        assert_eq!(refusal.error.kind, BUDGET_EXCEEDED);
        assert_eq!(refusal.error.budget_id, "tenant:acme");
        assert_eq!(refusal.error.ceiling_cents, 5);
        assert_eq!(refusal.error.spent_cents, 5);
        assert_eq!(refusal.error.reset_window_seconds, 60);
        assert_eq!(refusal.error.resets_at_unix, 160);
        // and a charge over the ceiling is denied, spending nothing more
        let refusal = budget.charge_at(&id, 1, 100).expect_err("denied");
        assert_eq!(refusal.error.spent_cents, 5);
        assert_eq!(budget.snapshot(&id).unwrap().spent_cents, 5);
    }

    #[test]
    fn no_configured_ceiling_means_the_default_and_a_zero_default_fails_closed() {
        let budget = Budget::new(config(0));
        let id = tenant("unlisted");
        let refusal = budget.check_at(&id, 100).expect_err("zero ceiling refuses");
        assert_eq!(refusal.error.ceiling_cents, 0);
        assert_eq!(refusal.error.spent_cents, 0);
    }

    #[test]
    fn a_tenant_override_replaces_the_default_ceiling() {
        let mut config = config(5);
        config.tenant_limits.insert("vip".to_string(), 100);
        let budget = Budget::new(config);
        assert!(budget.snapshot(&tenant("vip")).is_none());
        budget
            .charge_at(&tenant("vip"), 50, 100)
            .expect("vip has room");
        budget
            .charge_at(&tenant("plain"), 5, 100)
            .expect("plain reaches its default");
        assert!(
            budget.check_at(&tenant("plain"), 100).is_err(),
            "the default ceiling still binds the unlisted tenant"
        );
        budget
            .check_at(&tenant("vip"), 100)
            .expect("the override is what binds vip");
    }

    #[test]
    fn a_lane_has_its_own_budget_and_the_tenant_total_is_charged_too() {
        let budget = Budget::new(config(5));
        let lane = BudgetId::new("acme", Some("eu-1".to_string()));
        budget.charge_at(&lane, 3, 100).expect("lane admitted");
        let tenant_row = budget.snapshot(&tenant("acme")).expect("tenant row");
        let lane_row = budget.snapshot(&lane).expect("lane row");
        assert_eq!(
            tenant_row.spent_cents, 3,
            "the tenant total sees the lane spend"
        );
        assert_eq!(lane_row.spent_cents, 3);
        assert_eq!(lane_row.tenant, "acme/eu-1");
    }

    #[test]
    fn a_lane_cannot_spend_past_the_tenant_ceiling() {
        let budget = Budget::new(config(5));
        budget
            .charge_at(&BudgetId::new("acme", Some("eu-1".into())), 4, 100)
            .expect("first lane");
        let refusal = budget
            .charge_at(&BudgetId::new("acme", Some("us-1".into())), 2, 100)
            .expect_err("the tenant total is the ceiling");
        assert_eq!(refusal.error.budget_id, "tenant:acme/lane:us-1");
        // neither row advanced
        assert_eq!(budget.snapshot(&tenant("acme")).unwrap().spent_cents, 4);
        assert_eq!(
            budget
                .snapshot(&BudgetId::new("acme", Some("us-1".into())))
                .unwrap()
                .spent_cents,
            0
        );
    }

    #[test]
    fn the_window_resets_the_spend_and_the_ceiling_holds_again() {
        let budget = Budget::new(config(5));
        let id = tenant("acme");
        budget.charge_at(&id, 5, 100).expect("full");
        assert!(
            budget.check_at(&id, 120).is_err(),
            "still inside the window"
        );
        budget
            .check_at(&id, 160)
            .expect("the window rolled over at 160");
        assert_eq!(budget.snapshot(&id).unwrap().spent_cents, 0);
    }

    #[test]
    fn a_correction_reverses_spend_without_overwriting_the_admission() {
        let budget = Budget::new(config(10));
        let id = tenant("acme");
        budget.charge_at(&id, 7, 100).expect("admitted");
        budget.correct_at(&id, 5, 100);
        let row = budget.snapshot(&id).expect("row exists");
        assert_eq!(row.spent_cents, 2, "7 admitted minus 5 reversed");
        assert_eq!(row.corrected_cents, 5, "the reversal is its own entry");
        assert_eq!(row.corrections, 1);
        assert_eq!(row.admitted, 2, "the original admission is still counted");
        // The ceiling has room again, and a correction cannot refund more than is spent.
        budget.correct_at(&id, 100, 100);
        assert_eq!(budget.snapshot(&id).unwrap().spent_cents, 0);
    }

    #[test]
    fn a_zero_window_never_resets() {
        let mut config = config(5);
        config.window_seconds = 0;
        let budget = Budget::new(config);
        let id = tenant("acme");
        budget.charge_at(&id, 5, 100).expect("full");
        assert!(budget.check_at(&id, u64::MAX - 1).is_err());
    }

    #[test]
    fn the_refusal_is_the_typed_json_shape_the_floors_emit() {
        let refusal = BudgetRefusal::new(&tenant("acme"), 10, 10, 0, 60, 160);
        let json = serde_json::to_value(&refusal).expect("serializes");
        assert_eq!(json["error"]["type"], "budget_exceeded");
        assert_eq!(json["error"]["budget_id"], "tenant:acme");
        assert_eq!(json["error"]["ceiling_cents"], 10);
        assert_eq!(json["error"]["spent_cents"], 10);
        assert_eq!(json["error"]["reset_window_seconds"], 60);
        assert_eq!(json["error"]["resets_at_unix"], 160);
        let round_trip: BudgetRefusal = serde_json::from_value(json).expect("deserializes");
        assert_eq!(round_trip, refusal);
    }

    #[test]
    fn snapshots_are_scoped_to_one_tenant() {
        let budget = Budget::new(config(100));
        budget
            .charge_at(&BudgetId::new("acme", Some("eu-1".into())), 1, 100)
            .expect("acme lane");
        budget.charge_at(&tenant("globex"), 2, 100).expect("globex");
        let acme = budget.snapshots_for_tenant("acme");
        assert!(acme.iter().all(|row| row.tenant.starts_with("acme")));
        assert_eq!(acme.len(), 2, "the tenant row and its lane row");
        let globex = budget.snapshots_for_tenant("globex");
        assert_eq!(globex.len(), 1);
        assert_eq!(globex[0].tenant, "globex");
    }
}
