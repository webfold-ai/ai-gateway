//! Per-tenant quota state, layered on top of the platform's `quota::State` kernel.
//!
//! Phase 2.2-2.4 of RFC 0023: extend the global [`SpendLedger`](super::spend_ledger)
//! with a per-tenant view. Each tenant gets its own [`quota::State`] with the same
//! admit-spend-exactly-once invariant the global kernel enforces; the kernel itself
//! stays single-source-of-truth (no parallel counter implementation, no per-tenant
//! drift between copies).
//!
//! Access pattern: a single `Arc<Mutex<HashMap<TenantId, quota::State>>>` with a
//! default-state insertion on first sight. `pending/admit/void/deny/skip` mirror the
//! kernel's `Op` enum. The hashmap's `Mutex` is fine at this scale (the spend path
//! is single-digit microseconds on the kernel, and contention here is bounded by
//! tenant count, not request rate). For multi-pod deployments this should swap to a
//! sharded counter (Phase 8 — out of scope for this slice).

use crate::pipelines::quota::{self, Cost, Decision, Op, State};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// One row per tenant. Carries the live `State` plus the same observation counters
/// `SpendLedger` exposes at the global level.
#[derive(Debug, Clone)]
pub struct TenantState {
    pub quota: State,
    pub admitted: u64,
    pub denied: u64,
    pub voided: u64,
    /// Cents given back by reversing entries (`Op::CorrectSpend`). The row's `spent` is
    /// admissions minus corrections; this is the correction side of that sum, kept
    /// visible so a refund is an entry of its own, never a silent overwrite.
    pub corrected_cents: u64,
    /// How many reversing entries the row has taken.
    pub corrections: u64,
}

impl TenantState {
    fn new(limit: u64) -> Self {
        Self {
            quota: State::new(0, limit, 0),
            admitted: 0,
            denied: 0,
            voided: 0,
            corrected_cents: 0,
            corrections: 0,
        }
    }
}

/// Per-tenant spend ledger. Locks the map once per request; deep work happens on the
/// per-tenant [`State`] which is a POD triple.
#[derive(Clone)]
pub struct PerTenantQuota {
    inner: Arc<Mutex<HashMap<String, TenantState>>>,
    default_limit: u64,
}

impl PerTenantQuota {
    pub fn new(default_limit: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            default_limit,
        }
    }

    /// Apply an op to the tenant's state. Mirrors [`quota::decide`] exactly — this
    /// module is a multiplexer, not a re-implementation. The kernel returns the
    /// updated state plus a `Decision`; we keep the decision body and update our
    /// tenant-row counters. The function returns the same `Decision` so the call
    /// site can react identically.
    pub fn apply(&self, tenant: &str, op: Op, cost: Cost) -> Decision {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let row = guard
            .entry(tenant.to_string())
            .or_insert_with(|| TenantState::new(self.default_limit));
        let before = row.quota.spent;
        let (next_state, decision) = quota::decide(row.quota, op, cost);
        row.quota = next_state;
        match (op, decision) {
            (_, Decision::Admit) if matches!(op, Op::VoidSpend) => row.voided += 1,
            (Op::CorrectSpend, Decision::Admit) => {
                row.corrected_cents += before.saturating_sub(row.quota.spent);
                row.corrections += 1;
            }
            (_, Decision::Admit) => row.admitted += 1,
            (_, Decision::Deny { .. }) => row.denied += 1,
            (_, Decision::Skip) => {}
        }
        decision
    }

    /// Ensure a tenant row exists with `limit`, returning it. A row whose configured ceiling
    /// changed keeps its `spent` and adopts the new ceiling, never below what is already spent
    /// (the kernel's well-formedness): a ceiling lowered under the current spend therefore
    /// locks the budget until its window resets, rather than panicking or forgiving the spend.
    pub fn ensure(&self, tenant: &str, limit: u64) -> TenantState {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let row = guard
            .entry(tenant.to_string())
            .or_insert_with(|| TenantState::new(limit));
        if row.quota.limit != limit {
            row.quota.limit = limit.max(row.quota.spent);
        }
        row.clone()
    }

    /// Reset one tenant's budget window: spent and pending to zero, ceiling to `limit`.
    pub fn reset(&self, tenant: &str, limit: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let row = guard
            .entry(tenant.to_string())
            .or_insert_with(|| TenantState::new(limit));
        row.quota = State::new(0, limit, 0);
    }

    /// Apply one op across several rows **atomically**. `AdmitSpend` is all-or-nothing: either
    /// every row has a pending slot and room for `cost`, or no row changes at all (the caller
    /// owns the pending slots and must void them on denial). Every row's transition is still the
    /// kernel's own [`quota::decide`], never a re-implementation.
    pub fn apply_all(&self, rows: &[(&str, u64)], op: Op, cost: Cost) -> Decision {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        for (key, limit) in rows {
            let row = guard
                .entry((*key).to_string())
                .or_insert_with(|| TenantState::new(*limit));
            if row.quota.limit != *limit {
                row.quota.limit = (*limit).max(row.quota.spent);
            }
        }
        match op {
            Op::AdmitSpend => {
                let mut overage = 0u64;
                let mut admissible = true;
                for (key, _) in rows {
                    let row = guard.get(*key).expect("ensured above");
                    if row.quota.pending == 0 {
                        admissible = false;
                        break;
                    }
                    let next = row.quota.spent.saturating_add(cost);
                    if next > row.quota.limit {
                        admissible = false;
                        overage = overage.max(next - row.quota.limit);
                    }
                }
                if !admissible {
                    return Decision::Deny { overage };
                }
                for (key, _) in rows {
                    let row = guard.get_mut(*key).expect("ensured above");
                    let (next, decision) = quota::decide(row.quota, Op::AdmitSpend, cost);
                    debug_assert_eq!(decision, Decision::Admit);
                    row.quota = next;
                    row.admitted += 1;
                }
                Decision::Admit
            }
            _ => {
                let mut last = Decision::Skip;
                for (key, _) in rows {
                    let row = guard.get_mut(*key).expect("ensured above");
                    let before = row.quota.spent;
                    let (next, decision) = quota::decide(row.quota, op, cost);
                    row.quota = next;
                    match decision {
                        Decision::Admit => {
                            if matches!(op, Op::CorrectSpend) {
                                row.corrected_cents += before.saturating_sub(row.quota.spent);
                                row.corrections += 1;
                            } else {
                                row.admitted += 1;
                            }
                        }
                        Decision::Deny { .. } => row.denied += 1,
                        Decision::Skip => {}
                    }
                    last = decision;
                }
                last
            }
        }
    }

    /// Read the current state for one tenant without mutating anything.
    pub fn snapshot(&self, tenant: &str) -> Option<TenantState> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(tenant).cloned()
    }

    /// Read every tenant's state, for `/admin/quotas` style diagnostics.
    pub fn snapshot_all(&self) -> Vec<(String, TenantState)> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    pub fn tenant_count(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.len()
    }
}

/// Wire serialization shape for `/admin/quotas` — the kernel is the source of
/// truth, so the only fields the operator needs are the ones they'll act on.
#[derive(Debug, Serialize)]
pub struct QuotaSnapshot {
    pub tenant: String,
    pub spent_cents: u64,
    pub pending: u64,
    pub limit_cents: u64,
    pub well_formed: bool,
    pub admitted: u64,
    pub denied: u64,
    pub voided: u64,
    /// Cents reversed by corrections, and the number of correcting entries. Exposed so an
    /// operator can see that a row's spend was superseded rather than silently rewritten.
    pub corrected_cents: u64,
    pub corrections: u64,
}

impl From<(String, TenantState)> for QuotaSnapshot {
    fn from((tenant, row): (String, TenantState)) -> Self {
        Self {
            tenant,
            spent_cents: row.quota.spent,
            pending: row.quota.pending,
            limit_cents: row.quota.limit,
            well_formed: row.quota.is_well_formed(),
            admitted: row.admitted,
            denied: row.denied,
            voided: row.voided,
            corrected_cents: row.corrected_cents,
            corrections: row.corrections,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_admit_records_spent_exactly_once() {
        let q = PerTenantQuota::new(100);
        let decision = q.apply("acme", Op::RecordPending, 0);
        assert_eq!(decision, Decision::Admit); // RecordPending always admits (no cost).
        let decision = q.apply("acme", Op::AdmitSpend, 30);
        assert_eq!(decision, Decision::Admit);
        let row = q.snapshot("acme").unwrap();
        assert_eq!(row.quota.spent, 30);
        assert_eq!(row.admitted, 2);
    }

    #[test]
    fn apply_deny_does_not_change_state() {
        let q = PerTenantQuota::new(100);
        q.apply("acme", Op::RecordPending, 0);
        q.apply("acme", Op::AdmitSpend, 90);
        // Now spent = 90, pending = 0. A fresh RecordPending + AdmitSpend 30 would exceed.
        q.apply("acme", Op::RecordPending, 0);
        let decision = q.apply("acme", Op::AdmitSpend, 30);
        assert!(matches!(decision, Decision::Deny { .. }));
        let row = q.snapshot("acme").unwrap();
        assert_eq!(row.quota.spent, 90, "denial must not have advanced spent");
        assert_eq!(row.denied, 1);
    }

    #[test]
    fn apply_void_reduces_pending_without_advance() {
        let q = PerTenantQuota::new(100);
        q.apply("acme", Op::RecordPending, 0);
        q.apply("acme", Op::RecordPending, 0);
        let decision = q.apply("acme", Op::VoidSpend, 0);
        assert_eq!(decision, Decision::Admit); // void returns Admit (decrements pending only); voided counter is incremented in the multiplexer
        let row = q.snapshot("acme").unwrap();
        assert_eq!(row.quota.pending, 1);
        assert_eq!(row.quota.spent, 0);
        assert_eq!(
            row.voided, 1,
            "void path must track VoidSpend op-count separately from admit"
        );
    }

    #[test]
    fn tenants_get_separate_state() {
        let q = PerTenantQuota::new(100);
        q.apply("acme", Op::RecordPending, 0);
        q.apply("acme", Op::AdmitSpend, 50);
        // Brand-new tenant — must get its own state, not see acme's.
        q.apply("globex", Op::RecordPending, 0);
        let row = q
            .snapshot("globex")
            .expect("globex must exist after first op");
        assert_eq!(row.quota.spent, 0);
        assert_eq!(row.quota.limit, 100);
    }

    #[test]
    fn snapshot_all_returns_every_tenant() {
        let q = PerTenantQuota::new(100);
        q.apply("acme", Op::RecordPending, 0);
        q.apply("globex", Op::RecordPending, 0);
        let all = q.snapshot_all();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn apply_all_admits_every_row_or_none() {
        let q = PerTenantQuota::new(100);
        let rows = [("a", 100u64), ("b", 5u64)];
        for (key, _) in rows {
            q.apply(key, Op::RecordPending, 0);
        }
        // b has room for 10? no: 5 is its ceiling, so the whole admission is refused.
        let decision = q.apply_all(&rows, Op::AdmitSpend, 10);
        assert!(matches!(decision, Decision::Deny { .. }));
        assert_eq!(
            q.snapshot("a").unwrap().quota.spent,
            0,
            "a must not advance either"
        );
        assert_eq!(q.snapshot("b").unwrap().quota.spent, 0);
        assert_eq!(
            q.snapshot("a").unwrap().quota.pending,
            1,
            "pending is left to the caller"
        );

        for (key, _) in rows {
            q.apply(key, Op::VoidSpend, 0);
        }
        for (key, _) in rows {
            q.apply(key, Op::RecordPending, 0);
        }
        assert_eq!(q.apply_all(&rows, Op::AdmitSpend, 5), Decision::Admit);
        assert_eq!(q.snapshot("a").unwrap().quota.spent, 5);
        assert_eq!(q.snapshot("b").unwrap().quota.spent, 5);
    }

    #[test]
    fn ensure_never_lowers_a_ceiling_below_the_spend() {
        let q = PerTenantQuota::new(100);
        q.apply("acme", Op::RecordPending, 0);
        q.apply("acme", Op::AdmitSpend, 40);
        // A config reload lowers the ceiling to 10: the kernel's well-formedness wins, so the
        // row is locked at the existing spend rather than panicking or forgiving it.
        let row = q.ensure("acme", 10);
        assert_eq!(row.quota.spent, 40);
        assert_eq!(row.quota.limit, 40);
        assert!(row.quota.is_well_formed());
    }
}
