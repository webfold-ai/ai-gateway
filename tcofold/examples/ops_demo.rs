//! ops_demo — the operations-layer faces in one run (closed-form).
//!
//!   cargo run -q -p tcofold --example ops_demo
//!
//! Demonstrates the four faces built against INTENT-2026-08-30:
//!   calibration  — accumulate predicted-vs-actual, min-sample refit gate
//!   liquidity    — sell-through, survival λ, effective resale (900-in-180d vs 780-in-2wk)
//!   exposure     — duplicate caps (never five similar servers)
//!   fingerprint  — valuation_version (params change → version changes)

use tcofold::calibration::{refit_decision, CalibrationLedger, Outcome};
use tcofold::portfolio2::{within_caps, Exposure};
use tcofold::price::{
    effective_resale, expected_days, lambda, sell_through, valuation_fingerprint,
};

fn main() {
    println!("═══ ops-layer demo (closed-form) ═══");

    // ── calibration: the R740 price model refit gate ──────────────────────
    println!("\n── calibration (closed-loop learning) ──");
    let mut ledger = CalibrationLedger::new();
    // a single sale must NEVER refit (the user's no-one-sale rule)
    ledger.record(Outcome {
        family: "R740".into(),
        price_predicted: 620.0,
        price_actual: 500.0,
        resale_predicted: 0.0,
        resale_actual: 0.0,
        power_predicted_w: 0.0,
        power_actual_w: 0.0,
        date: "2026-08-30".into(),
    });
    let cal = ledger.by_family();
    println!("  1 sale  → {}", format_decisions(&cal[0]));
    // after 10 sales with systematic over-prediction, refit fires
    for i in 0..10 {
        ledger.record(Outcome {
            family: "R740".into(),
            price_predicted: 620.0,
            price_actual: 580.0,
            resale_predicted: 0.0,
            resale_actual: 0.0,
            power_predicted_w: 0.0,
            power_actual_w: 0.0,
            date: "2026-08-30".into(),
        });
        let _ = i;
    }
    let cal = ledger.by_family();
    println!("  11 sales → {}", format_decisions(&cal[0]));

    // ── liquidity: the 900-in-180d vs 780-in-2wk comparison ───────────────
    println!("\n── liquidity (sell-through + time-to-sale) ──");
    let st = sell_through(30, 10);
    let l_slow = lambda(0.0, 50.0, 0.5);
    let l_fast = lambda(0.4, 95.0, 2.0);
    let r_slow = effective_resale(900.0, expected_days(l_slow), 0.35);
    let r_fast = effective_resale(780.0, expected_days(l_fast), 0.35);
    println!(
        "  sell-through {:.0}% · slow λ={:.3} ({}d) · fast λ={:.3} ({}d)",
        st * 100.0,
        l_slow,
        expected_days(l_slow) as i64,
        l_fast,
        expected_days(l_fast) as i64
    );
    println!(
        "  effective resale: 900-slow → A${r_slow:.0}  vs  780-fast → A${r_fast:.0}  {}",
        if r_fast > r_slow {
            "⇒ the fast item is the better buy"
        } else {
            "⇐ check λ assumptions"
        }
    );

    // ── exposure: don't recommend five similar servers ───────────────────
    println!("\n── exposure caps ──");
    let caps = Exposure {
        cap_per_family: 2,
        cap_per_class: 2,
    };
    let cands = ["R740-A", "R740-B", "R740-C", "R740-D", "MS-01", "X99"];
    let kept = within_caps(&cands, &caps);
    println!(
        "  {} candidates → {} kept (cap 2/family, 2/class): {:?}",
        cands.len(),
        kept.len(),
        kept
    );

    // ── valuation version ──────────────────────────────────────────────────────
    println!("\n── valuation version ──");
    let v1 = valuation_fingerprint(&[0.34, 0.14, 4.0]);
    let v2 = valuation_fingerprint(&[0.34, 0.14, 4.0]);
    let v3 = valuation_fingerprint(&[0.36, 0.14, 4.0]);
    println!(
        "  tariff/0.14/4y → {:#x}{}",
        v1,
        if v1 == v2 { " (stable)" } else { " (DRIFT)" }
    );
    println!(
        "  tariff/0.36/4y → {:#x}{}",
        v3,
        if v1 != v3 {
            " — param change detected, old scores stay versioned"
        } else {
            ""
        }
    );

    // ── deployment economics on the REAL fleet (uses + ops faces) ────────
    println!("\n── deployment economics — real fleet nodes (uses + ops) ──");
    use tcofold::ops::{Availability, Liability, OpsProfile};
    use tcofold::uses::{rank_modes, rank_modes_with_ops, Mode, NodeProfile, Rates};
    let rates = Rates::default();
    // ops for a 24/7 service node with interstate spares + data-holding liability
    let ops_profile = OpsProfile {
        availability: Availability::ThreeNines,
        incidents_per_year: 3.0,
        recovery_labor_hours: 2.0,
        sla_penalty_per_incident: 100.0,
        spares_geography: 1.5,
        capex: 800.0,
        labor_rate_aud_hour: 60.0,
        ..Default::default()
    };
    let liability = Liability {
        breach_prob: 0.04,
        breach_cost: 2500.0,
        notification_legal: 700.0,
        compliance_aud_year: 240.0,
        insurance_aud_year: 150.0,
    };
    for n in tcofold::fleet::DEFAULT_FLEET {
        let profile = NodeProfile {
            cores: n.cores,
            ram_gb: n.ram_gb,
            storage_tb: 4.0,
            idle_w: n.idle_w,
            load_w: n.load_w,
            on_hours: 24.0,
        };
        let capacity = rank_modes(&profile, &rates, 800.0);
        let with_ops = rank_modes_with_ops(&profile, &rates, 800.0, &ops_profile, &liability);
        println!(
            "\n  {} {} ({}c/{}t, {}GB, {}W)",
            n.name, n.nic, n.cores, n.threads, n.ram_gb as i64, n.idle_w
        );
        for (i, e) in with_ops.iter().enumerate() {
            let cap_margin = capacity
                .iter()
                .find(|c| c.mode == e.mode)
                .map(|c| c.monthly_margin)
                .unwrap_or(0.0);
            let flag = if e.monthly_margin < 0.0 { " LOSS" } else { "" };
            println!("    #{i} {:<14} rev ${:>7.0}/mo margin ${:>7.0}/mo (cap-only ${:>7.0}) ${:>5.0}/kWh payback {:>4}{}",
                e.mode.label(), e.monthly_revenue, e.monthly_margin, cap_margin, e.margin_per_kwh,
                if e.payback_months.is_finite() { format!("{:.0}mo", e.payback_months) } else { "∞".into() }, flag);
        }
        let _ = Mode::Services; // referenced
    }
    println!(
        "\n  (rates are SYNTHETIC — power at ${:.2}/kWh; the structure is the point)",
        rates.elec_aud_per_kwh
    );
}

fn format_decisions(c: &tcofold::calibration::FamilyCalibration) -> String {
    match refit_decision(c) {
        tcofold::calibration::Refit::NotReady { n } => format!("not-ready (n={n} < 8) — no refit"),
        tcofold::calibration::Refit::NoChange { reason } => format!("no-change ({reason})"),
        tcofold::calibration::Refit::Refit { suggested_shift, n } => {
            format!("REFIT price shift {suggested_shift:+.0} (remove bias) after n={n} sales")
        }
    }
}
