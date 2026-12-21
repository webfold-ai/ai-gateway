//! quota — the quota decision kernel and the "spend exactly once" invariant.
//!
//! Ported verbatim from syndesi's `loop_::quota` (github.com/Ptyktos/syndesi) — the pure kernel
//! only (`State`/`Op`/`Decision`/`decide`/`fold_ops`/`admit_spend_exactly_once`). Syndesi's
//! `cost_of_usage`/`sum_costs` bridge functions (which convert `crate::meta::usage::Usage`
//! token counts into a `Cost`) did NOT port — they depend on syndesi's own per-model pricing
//! table (`meta::usage::cost_of`), which lives in a 9900-line file with real internal drift
//! (a second, differently-shaped `CostEvent` struct exists alongside `SpendEvent`) and was
//! being concurrently edited by another session at the time of this port. Wired into ai-gateway
//! via `PluginConfig::SpendLedger` (see `super::pipeline`) — the plugin takes `cost_cents` as a
//! real per-request input rather than porting a pricing table that would drift from source.
//!
//! This is the Rust (rung-3) realization of the Lean (rung-2) law in
//! `~/projects/song/Song/Quota.lean`. The law is proven machine-checked there; this file is
//! the system realization the rest of syndesi calls. Every other loopx-shaped facade in
//! `loop::*` eventually asks this kernel for a decision.
//!
//! ## The law, in one paragraph
//!
//! A spend goes through three phases: `recordPending` (queue a permit for a not-yet-validated
//! writeback), `admitSpend` (the validated writeback lands: spent += cost, pending -= 1), or
//! `voidSpend` (the pending is canceled: pending -= 1, spent unchanged). Plus the two
//! no-cost branches: `skip` (quiet skip / preflight / dry-run; no state change) and `deny`
//! (rejected up front; no state change). The invariant is "spend exactly once after validated
//! writeback": admit advances `spent` by EXACTLY the cost AND decrements `pending` by 1 —
//! the only state change. Admit on a state with no pending fails closed (returns Deny, no
//! state change). Admit that would exceed the limit fails closed (returns Deny with the
//! overage amount). Skip and deny never move `spent`. Quiet skips, preflight failures, and
//! dry-runs never spend.
//!
//! ## Hot path: deterministic, no LLM
//!
//! Per the lean-core discipline (Web.lean sweep, fail-closed on ambiguous state, no LLM on
//! the kernel path), the decision is a pure function over typed inputs:
//!
//!     decide(state, op, cost) -> (state', decision)
//!
//! The kernel never calls the LLM. LLMs are confined to cold "proposal" lanes (the existing
//! `coder.rs` / `crate::agent::coder::CodeAction` path), and the kernel decides whether to admit a
//! validated writeback.
//!
//! ## Cost input
//!
//! The `cost` parameter is the validated spend amount, supplied by the caller — the kernel does
//! not compute it. In this port, `pipelines::spend_ledger` derives it from the real
//! `usage.total_tokens` a provider's response reports, times the operator-configured
//! `cost_cents_per_1k_tokens` — no pricing table lives in this file, on purpose (see this
//! module's top-of-file provenance note). This keeps the kernel pure either way.
//!
//! ## Lean ↔ Rust naming
//!
//! The Rust enums use the same constructors as the Lean ones, so the theorem names in
//! `Song/Quota.lean` map directly: `Song.Quota.spend_exactly_once` ↔
//! `loop::quota::spend_exactly_once` (the Rust proof here is `cargo test`, not a Lean proof;
//! the Lean side stays the machine-checked law).

/// The cost unit — `u64` cents. The Lean side uses `Nat`.
pub type Cost = u64;

/// The quota state, machine-facing. The Lean law's `State` lifted to `u64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct State {
    pub spent: u64,
    pub limit: u64,
    pub pending: u64,
}

impl State {
    /// Construct a fresh state. `spent` must be ≤ `limit`; panics on violation so the
    /// caller cannot construct an ill-formed state by accident (matches the Lean
    /// `wellFormed` discipline — every value-level state is well-formed by construction).
    #[must_use]
    pub fn new(spent: u64, limit: u64, pending: u64) -> Self {
        assert!(
            spent <= limit,
            "quota::State::new: spent {spent} > limit {limit} (well-formedness)"
        );
        Self {
            spent,
            limit,
            pending,
        }
    }

    /// The well-formedness predicate — `spent ≤ limit`. Mirrors `Song.Quota.State.wellFormed`.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.spent <= self.limit
    }
}

/// The five quota operations of the port. Mirrors `Song.Quota.Op`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// A new pending spend is queued (validation in flight).
    RecordPending,
    /// The validated spend lands: pending -= 1, spent += cost.
    AdmitSpend,
    /// The pending is canceled: pending -= 1, spent unchanged.
    VoidSpend,
    /// The attempt is rejected (e.g. pre-check failure). No state change.
    Deny,
    /// The attempt costs nothing (preflight / dry-run / quiet). No state change.
    Skip,
    /// A reversing entry for an earlier admitted spend: spent -= cost, pending unchanged.
    ///
    /// This one is the gateway's extension, not part of the Lean port. The Lean law has no
    /// reversal because a validated writeback is final; in the streaming meter a provider's
    /// later usage chunk is MORE authoritative than the pre-usage estimate charged at span
    /// start, so the estimate is superseded by a correction rather than kept as a second
    /// charge (Orca item 739, the item 203 / 367 money-path rule). `cost` is capped at the
    /// row's `spent` (the `saturating_sub`, symmetric with `AdmitSpend`'s `saturating_add`),
    /// so a correction can never make the state ill-formed or refund another request's spend.
    CorrectSpend,
}

/// The decision the kernel returns. Mirrors `Song.Quota.Decision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The spend was admitted.
    Admit,
    /// The spend was rejected. `overage` is the amount that WOULD have exceeded the limit
    /// (`0` for fail-closed without overage, e.g. no pending or over-limit on admit).
    Deny { overage: u64 },
    /// The operation was a no-cost skip.
    Skip,
}

/// Pure decision function. `decide(s, op, cost) → (s', decision)`. This is the Rust
/// mirror of `Song.Quota.step`; the Lean file is the machine-checked law, this is the
/// system realization.
///
/// The `cost` argument is only meaningful for `Op::AdmitSpend`; for every other op it
/// is ignored. Callers should pass `0` for non-admit ops for clarity.
#[must_use]
pub fn decide(s: State, op: Op, cost: Cost) -> (State, Decision) {
    match op {
        Op::Skip => (s, Decision::Skip),
        Op::Deny => (s, Decision::Deny { overage: 0 }),
        Op::RecordPending => (
            State {
                spent: s.spent,
                limit: s.limit,
                pending: s.pending.saturating_add(1),
            },
            Decision::Admit,
        ),
        Op::VoidSpend => {
            if s.pending > 0 {
                (
                    State {
                        spent: s.spent,
                        limit: s.limit,
                        pending: s.pending - 1,
                    },
                    Decision::Admit,
                )
            } else {
                (s, Decision::Deny { overage: 0 })
            }
        }
        Op::AdmitSpend => {
            if s.pending == 0 {
                // fail-closed: no pending to admit against
                return (s, Decision::Deny { overage: 0 });
            }
            let next_spent = s.spent.saturating_add(cost);
            if next_spent > s.limit {
                // fail-closed: validated writeback would exceed the limit
                let overage = next_spent - s.limit;
                (s, Decision::Deny { overage })
            } else {
                (
                    State {
                        spent: next_spent,
                        limit: s.limit,
                        pending: s.pending - 1,
                    },
                    Decision::Admit,
                )
            }
        }
        Op::CorrectSpend => (
            State {
                spent: s.spent.saturating_sub(cost),
                ..s
            },
            Decision::Admit,
        ),
    }
}

// ── The spend-exactly-once invariant, in Rust. ──

/// **The headline invariant, Rust form.** If a pending exists and the cost fits,
/// `decide(s, AdmitSpend, cost)` advances `spent` by EXACTLY `cost` and decrements `pending`
/// by 1. The `cost_of` cell from `crate::meta::usage::Usage` is the unit-of-account; the kernel never
/// decides the cost, only whether to admit it. This is the `Song.Quota.spend_exactly_once`
/// law restated in Rust.
pub fn admit_spend_exactly_once(s: State, cost: Cost) -> Option<State> {
    if s.pending == 0 || s.spent.saturating_add(cost) > s.limit {
        return None;
    }
    Some(State {
        spent: s.spent + cost,
        limit: s.limit,
        pending: s.pending - 1,
    })
}

// ── Convenience: one-shot admission over a sequence of validated writes. ──

/// Fold a sequence of `(op, cost)` over an initial state, returning the final state and
/// the LAST decision observed. Pure; matches `Song.Quota.foldOps`.
#[must_use]
pub fn fold_ops(initial: State, ops: &[(Op, Cost)]) -> (State, Option<Decision>) {
    let mut state = initial;
    let mut last = None;
    for &(op, cost) in ops {
        let (s, d) = decide(state, op, cost);
        state = s;
        last = Some(d);
    }
    (state, last)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Mirrors of the Lean `#guard` witnesses ──

    #[test]
    fn skip_is_a_full_noop() {
        let s = State::new(0, 100, 0);
        let (s2, d) = decide(s, Op::Skip, 0);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Skip);
    }

    #[test]
    fn skip_preserves_arbitrary_state() {
        let s = State::new(50, 100, 0);
        let (s2, d) = decide(s, Op::Skip, 0);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Skip);
    }

    #[test]
    fn deny_is_a_full_noop() {
        let s = State::new(50, 100, 0);
        let (s2, d) = decide(s, Op::Deny, 0);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Deny { overage: 0 });
    }

    #[test]
    fn record_pending_bumps_pool_does_not_move_spent() {
        let s = State::new(50, 100, 0);
        let (s2, d) = decide(s, Op::RecordPending, 0);
        assert_eq!(s2.pending, 1);
        assert_eq!(s2.spent, s.spent);
        assert_eq!(s2.limit, s.limit);
        assert_eq!(d, Decision::Admit);
    }

    #[test]
    fn admit_spend_advances_spent_and_decrements_pending() {
        let s = State::new(50, 100, 1);
        let (s2, d) = decide(s, Op::AdmitSpend, 30);
        assert_eq!(s2.spent, 80);
        assert_eq!(s2.pending, 0);
        assert_eq!(s2.limit, s.limit);
        assert_eq!(d, Decision::Admit);
    }

    #[test]
    fn admit_spend_with_no_pending_is_fail_closed() {
        let s = State::new(80, 100, 0);
        let (s2, d) = decide(s, Op::AdmitSpend, 30);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Deny { overage: 0 });
    }

    #[test]
    fn admit_spend_over_limit_is_fail_closed_with_overage() {
        let s = State::new(90, 100, 1);
        let (s2, d) = decide(s, Op::AdmitSpend, 30);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Deny { overage: 20 });
    }

    #[test]
    fn void_spend_consumes_pending_does_not_move_spent() {
        let s = State::new(50, 100, 2);
        let (s2, d) = decide(s, Op::VoidSpend, 0);
        assert_eq!(s2.spent, s.spent);
        assert_eq!(s2.pending, 1);
        assert_eq!(d, Decision::Admit);
    }

    #[test]
    fn void_spend_with_no_pending_is_fail_closed() {
        let s = State::new(50, 100, 0);
        let (s2, d) = decide(s, Op::VoidSpend, 0);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Deny { overage: 0 });
    }

    #[test]
    fn correct_spend_reverses_an_admitted_spend_and_never_over_refunds() {
        let s = State::new(50, 100, 0);
        let (s2, d) = decide(s, Op::CorrectSpend, 30);
        assert_eq!(s2.spent, 20);
        assert_eq!(s2.pending, s.pending, "a correction consumes no pending");
        assert_eq!(d, Decision::Admit);
        // A correction larger than the row's spend is capped, not underflowed.
        let (s3, d3) = decide(s2, Op::CorrectSpend, 30);
        assert_eq!(s3.spent, 0);
        assert!(s3.is_well_formed());
        assert_eq!(d3, Decision::Admit);
    }

    // ── The spend-exactly-once headline invariant ──

    #[test]
    fn spend_exactly_once_admit_returns_some() {
        let s = State::new(50, 100, 1);
        let s2 = admit_spend_exactly_once(s, 30).expect("pending + fitting cost → admit");
        assert_eq!(s2.spent, 80);
        assert_eq!(s2.pending, 0);
        assert_eq!(s2.limit, s.limit);
    }

    #[test]
    fn spend_exactly_once_no_pending_returns_none() {
        let s = State::new(50, 100, 0);
        assert_eq!(admit_spend_exactly_once(s, 30), None);
    }

    #[test]
    fn spend_exactly_once_over_limit_returns_none() {
        let s = State::new(90, 100, 1);
        assert_eq!(admit_spend_exactly_once(s, 30), None);
    }

    // ── Well-formedness preservation (the invariant-3 form) ──

    #[test]
    fn admit_preserves_well_formed_when_fits() {
        let s = State::new(50, 100, 1);
        let (s2, _) = decide(s, Op::AdmitSpend, 30);
        assert!(s2.is_well_formed());
    }

    #[test]
    fn void_preserves_well_formed() {
        let s = State::new(50, 100, 1);
        let (s2, _) = decide(s, Op::VoidSpend, 0);
        assert_eq!(s2.spent, s.spent);
        assert!(s2.is_well_formed());
    }

    #[test]
    fn skip_and_deny_preserve_well_formed() {
        let s = State::new(50, 100, 1);
        assert!(decide(s, Op::Skip, 0).0.is_well_formed());
        assert!(decide(s, Op::Deny, 0).0.is_well_formed());
    }

    #[test]
    fn record_pending_preserves_well_formed() {
        let s = State::new(50, 100, 1);
        assert!(decide(s, Op::RecordPending, 0).0.is_well_formed());
    }

    // ── fold_ops end-to-end ──

    #[test]
    fn fold_ops_skip_and_deny_are_invariants() {
        let s = State::new(50, 100, 0);
        let (s2, last) = fold_ops(s, &[(Op::Skip, 0), (Op::Deny, 0), (Op::Skip, 0)]);
        assert_eq!(s2, s);
        assert_eq!(last, Some(Decision::Skip));
    }

    #[test]
    fn fold_ops_record_then_admit_round_trip() {
        // Record pending twice, admit once, void once: the void consumes the second
        // pending, so the second admit fails closed (spend-exactly-once). Final spent
        // is just the first admit's cost (10).
        let s = State::new(50, 100, 0);
        let (s2, last) = fold_ops(
            s,
            &[
                (Op::RecordPending, 0),
                (Op::RecordPending, 0),
                (Op::AdmitSpend, 10),
                (Op::VoidSpend, 0),
                (Op::AdmitSpend, 5),
            ],
        );
        assert_eq!(s2.spent, 60); // 50 + 10 (only the first admit lands; second fails closed)
        assert_eq!(s2.pending, 0);
        assert_eq!(last, Some(Decision::Deny { overage: 0 }));
    }

    #[test]
    fn fold_ops_three_admits_three_spends() {
        // Record three pendings, admit three costs — the only path that spends all three.
        let s = State::new(50, 100, 0);
        let (s2, last) = fold_ops(
            s,
            &[
                (Op::RecordPending, 0),
                (Op::RecordPending, 0),
                (Op::RecordPending, 0),
                (Op::AdmitSpend, 10),
                (Op::AdmitSpend, 5),
                (Op::AdmitSpend, 3),
            ],
        );
        // 50 + 10 + 5 + 3 = 68; 3 pendings - 1 - 1 - 1 = 0
        assert_eq!(s2.spent, 68);
        assert_eq!(s2.pending, 0);
        assert_eq!(last, Some(Decision::Admit));
    }

    // ── The observed 2026-07-21 quota shapes from `failover::classify_attempt` ──
    //
    // These are the verbatim observed shapes the live system already codifies
    // (`src/failover.rs::classify_failure_text`). The kernel treats them as ordinary
    // quota decisions; the integration is in `decide_for_classification` below.

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum AttemptKind {
        Served,
        Quota,
        RateLimit,
        Stall,
        Empty,
        Error,
    }

    /// Project a failover-classified attempt onto a quota kernel decision. This is the
    /// seam where the existing `failover.rs::FailKind` lives alongside the loop quota
    /// kernel: the loop kernel is the spend side; failover is the model-chain side; they
    /// meet here for one turn.
    #[must_use]
    pub fn decide_for_classification(s: State, kind: AttemptKind, cost: Cost) -> (State, Decision) {
        match kind {
            // Served: the validated writeback lands — admit the spend.
            AttemptKind::Served => decide(s, Op::AdmitSpend, cost),
            // Quota / rate-limit / error: the attempt is denied — no state change.
            AttemptKind::Quota | AttemptKind::RateLimit | AttemptKind::Error => {
                decide(s, Op::Deny, 0)
            }
            // Stall: quiet skip — no state change (the loopx quiet-skip path).
            AttemptKind::Stall => decide(s, Op::Skip, 0),
            // Empty: same — quiet skip.
            AttemptKind::Empty => decide(s, Op::Skip, 0),
        }
    }

    #[test]
    fn observed_quota_message_classifies_as_deny_no_state_change() {
        // Verbatim from the 2026-07-21 session's kimi-for-coding failures:
        // "You've reached your usage limit for this billing cycle." — this is the
        // upstream `failover::FailKind::Quota` shape.
        let s = State::new(50, 100, 1);
        let (s2, d) = decide_for_classification(s, AttemptKind::Quota, 0);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Deny { overage: 0 });
    }

    #[test]
    fn observed_stall_classifies_as_skip_no_state_change() {
        // The deepseek-v4-flash shape: real content, then never completes.
        let s = State::new(50, 100, 1);
        let (s2, d) = decide_for_classification(s, AttemptKind::Stall, 0);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Skip);
    }

    #[test]
    fn observed_empty_classifies_as_skip_no_state_change() {
        // The glm-5.2 shape: "succeeds" with nothing.
        let s = State::new(50, 100, 1);
        let (s2, d) = decide_for_classification(s, AttemptKind::Empty, 0);
        assert_eq!(s2, s);
        assert_eq!(d, Decision::Skip);
    }

    #[test]
    fn observed_served_admits_the_validated_writeback() {
        // The minimax/MiniMax-M2.7 shape: served full responses. Admit with cost.
        let s = State::new(50, 100, 1);
        let (s2, d) = decide_for_classification(s, AttemptKind::Served, 30);
        assert_eq!(s2.spent, 80);
        assert_eq!(s2.pending, 0);
        assert_eq!(d, Decision::Admit);
    }

    #[test]
    fn observed_rate_limit_and_error_classify_as_deny_no_state_change() {
        let s = State::new(50, 100, 1);
        for kind in [AttemptKind::RateLimit, AttemptKind::Error] {
            let (s2, d) = decide_for_classification(s, kind, 30);
            assert_eq!(s2, s);
            assert_eq!(d, Decision::Deny { overage: 0 });
        }
    }
}
