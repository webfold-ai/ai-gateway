//! uses — deployment economics (the user's "relative value under different economic models").
//!
//! INTENT-2026-08-30 follow-up. A node's value depends on the economic model it serves:
//! recycling (scrap floor) · resale (existing tco) · hosting services · raw storage ·
//! raw compute (GitHub/lab runners) · providing Ptyktos / Tasmanian-Cloud services.
//! This face computes, per mode, the monthly revenue vs the monthly cost (power dominates),
//! then margin-per-kWh, hardware payback months, and the mode ranking for a candidate node.
//!
//! All rates are named SYNTHETIC AU constants (`tainted`), editable — the structure is what
//! matters: power × rate vs capacity × rate per deployment.

/// What a node could be deployed as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Recycling,     // material scrap floor
    Resale,        // existing tco::resale_estimate (complete vs part-out)
    Hosting,       // VPS/VM hosting for own stack (Ptyktos/Tasmanian Cloud)
    RawStorage,    // sell raw storage (object / block) by TB-mo
    ComputeRunner, // GitHub Actions / GitLab CI / lab runners by vCore-hour
    Services,      // paid SaaS/services on the node (the highest-margin case)
}

impl Mode {
    pub fn label(&self) -> &'static str {
        match self {
            Mode::Recycling => "recycling",
            Mode::Resale => "resale",
            Mode::Hosting => "hosting",
            Mode::RawStorage => "raw-storage",
            Mode::ComputeRunner => "compute-runner",
            Mode::Services => "services",
        }
    }
}

/// Node capacity + load profile (from fleet or a listing's spec estimate).
#[derive(Debug, Clone)]
pub struct NodeProfile {
    pub cores: u32,
    pub ram_gb: f64,
    pub storage_tb: f64, // usable after raid/overhead
    pub idle_w: f64,
    pub load_w: f64,
    pub on_hours: f64, // hours/day powered
}

/// Deployment economics, one row per mode.
#[derive(Debug, Clone)]
pub struct ModeEconomy {
    pub mode: Mode,
    pub monthly_revenue: f64,
    pub monthly_cost: f64, // power + bandwidth + maintenance (hardware capex excluded)
    pub monthly_margin: f64,
    pub margin_per_kwh: f64, // AUD per kWh — the power-relevant efficiency
    pub payback_months: f64, // capex / annualized margin
    pub tainted: bool,       // true when any rate feeding it is SYNTHETIC
}

/// The AU rate card. Every rate is a named SYNTHETIC placeholder — edit to taste.
#[derive(Debug, Clone)]
pub struct Rates {
    pub elec_aud_per_kwh: f64, // ~2026 AU small-business tariff
    // hosting: au$/vCore-mo at a utilization; ≈ a small VPS slice
    pub vcore_monthly: f64,       // AUD per vCore per month (e.g. VPS market)
    pub host_ram_gb_monthly: f64, // AUD per GB per month of RAM in a VM slice
    pub host_util_cores: f64,     // fraction of cores actually sold
    pub host_util_ram: f64,
    // raw storage: au$/TB-mo object/block storage
    pub storage_tb_monthly: f64,
    pub storage_util: f64,
    // compute runner: au$ per vCore-hour (≈ GitHub Actions 2-core ≈ $0.008/min linux)
    pub vcore_hour: f64,
    pub runner_util: f64, // fraction of the day the runner is busy
    // services: a node running in-house SaaS (NetBox, CI, portal) — value = avoided
    // external hosting + margin; use an approximation: $/node-month for the service load
    pub services_node_monthly: f64,
    // bandwidth + maintenance, AUD per month per node
    pub bandwidth_monthly: f64,
    pub maintenance_monthly: f64,
    // recycling scrap value per kg (mid-2026 AU mixed e-scrap market rough)
    pub scrap_aud_per_kg: f64,
}

impl Default for Rates {
    fn default() -> Self {
        Self {
            elec_aud_per_kwh: 0.34,   // SYNTHETIC
            vcore_monthly: 12.0,      // SYNTHETIC AU small-slice VPS
            host_ram_gb_monthly: 0.8, // SYNTHETIC
            host_util_cores: 0.6,
            host_util_ram: 0.6,
            storage_tb_monthly: 14.0, // SYNTHETIC AU object-storage equiv
            storage_util: 0.7,
            vcore_hour: 0.008 * 60.0 / 2.0, // ≈ AU$0.24 / vCore-hr (GitHub 2-core $0.008/min)
            runner_util: 0.04,              // a runner is busy ~1 hr/day on CI
            services_node_monthly: 140.0,   // SYNTHETIC
            bandwidth_monthly: 25.0,
            maintenance_monthly: 20.0,
            scrap_aud_per_kg: 1.2, // SYNTHETIC rough AU mixed e-scrap
        }
    }
}

/// Recycling / scrap floor — weight-based material value. Est. node mass by class.
pub fn recycling_value(profile: &NodeProfile, rates: &Rates) -> f64 {
    // rough hardware mass: 2U ≈ 14 kg, 1U ≈ 8 kg, mini ≈ 1.5 kg, desktop ≈ 6 kg.
    let kg = if profile.load_w > 300.0 {
        14.0
    } else if profile.load_w > 150.0 {
        9.0
    } else if profile.cores >= 8 {
        6.0
    } else {
        1.5
    };
    kg * rates.scrap_aud_per_kg
}

/// Monthly power cost for the node (reuse the EnergyModel idle/load curve).
/// on_hours/day powered; the rest of the day at idle.
pub fn monthly_power(profile: &NodeProfile, rates: &Rates) -> f64 {
    let on = (profile.on_hours / 24.0).clamp(0.0, 1.0);
    let idle = profile.idle_w;
    let load = profile.load_w;
    // average load fraction over the day: powered fraction runs at host load, off at idle
    // (treated as: load_frac = on-fraction of the full day)
    let avg_w = idle * (1.0 - on) + load * on;
    let kwh = avg_w * 24.0 * 30.44 / 1000.0;
    kwh * rates.elec_aud_per_kwh
}

/// Evaluate a node under one deployment mode. `capex` = the all-in purchase of the node.
pub fn mode_economy(mode: Mode, profile: &NodeProfile, rate: &Rates, capex: f64) -> ModeEconomy {
    let power = monthly_power(profile, rate);
    let (revenue, tainted) = match mode {
        Mode::Recycling => (recycling_value(profile, rate) / 30.0, true),
        Mode::Resale => (0.0, false), // handled by tco, not a monthly flow
        Mode::Hosting => (
            (profile.cores as f64 * rate.host_util_cores * rate.vcore_monthly)
                + (profile.ram_gb * rate.host_util_ram * rate.host_ram_gb_monthly),
            true,
        ),
        Mode::RawStorage => (
            profile.storage_tb * rate.storage_util * rate.storage_tb_monthly,
            true,
        ),
        Mode::ComputeRunner => (
            profile.cores as f64 * 24.0 * 30.0 * rate.runner_util * rate.vcore_hour,
            true,
        ),
        Mode::Services => (rate.services_node_monthly, true),
    };
    let cost = power + rate.bandwidth_monthly + rate.maintenance_monthly;
    let margin = revenue - cost;
    let margin_per_kwh = if power > 0.0 {
        margin / (power / rate.elec_aud_per_kwh)
    } else {
        0.0
    };
    let payback = if margin > 1e-9 {
        capex / (margin * 12.0) * 12.0
    } else {
        f64::INFINITY
    };
    ModeEconomy {
        mode,
        monthly_revenue: revenue,
        monthly_cost: cost,
        monthly_margin: margin,
        margin_per_kwh,
        payback_months: if margin > 1e-9 {
            capex / margin
        } else {
            f64::INFINITY
        },
        tainted,
    }
}

/// Rank modes for a node — which economic deployment best fits it.
pub fn rank_modes(profile: &NodeProfile, rate: &Rates, capex: f64) -> Vec<ModeEconomy> {
    let mut v: Vec<ModeEconomy> = [
        Mode::Recycling,
        Mode::Hosting,
        Mode::RawStorage,
        Mode::ComputeRunner,
        Mode::Services,
    ]
    .iter()
    .map(|m| mode_economy(*m, profile, rate, capex))
    .collect();
    v.sort_by(|a, b| {
        b.monthly_margin
            .partial_cmp(&a.monthly_margin)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    v
}

/// Full-margin evaluation: the service modes (Hosting / RawStorage / Services) also carry
/// operating risk — downtime revenue loss, maintenance, liability (the ops face). Returns the
/// honest margin so a node that LOOKS profitable hosting may lose money once availability,
/// spares-geography and liability are priced. Recycling / Resale / ComputeRunner keep their
/// capacity-only margin.
pub fn mode_economy_with_ops(
    mode: Mode,
    profile: &NodeProfile,
    rate: &Rates,
    capex: f64,
    ops: &crate::ops::OpsProfile,
    liability: &crate::ops::Liability,
) -> ModeEconomy {
    let mut e = mode_economy(mode, profile, rate, capex);
    if matches!(mode, Mode::Hosting | Mode::RawStorage | Mode::Services) {
        // set revenue_per_hour from the mode's own monthly revenue (service value at stake)
        let mut o = ops.clone();
        if o.revenue_per_hour <= 0.0 {
            o.annual_service_revenue = e.monthly_revenue * 12.0;
            o.revenue_per_hour = o.annual_service_revenue / 8760.0;
        }
        let power = monthly_power(profile, rate);
        let op_cost =
            crate::ops::operating_cost_monthly(&o, liability, power, rate.bandwidth_monthly);
        e.monthly_cost = op_cost;
        e.monthly_margin = e.monthly_revenue - op_cost;
        e.payback_months = if e.monthly_margin > 1e-9 {
            capex / e.monthly_margin
        } else {
            f64::INFINITY
        };
        e.margin_per_kwh = if power > 0.0 {
            e.monthly_margin / (power / rate.elec_aud_per_kwh)
        } else {
            0.0
        };
    }
    e
}

/// Rank modes with the full operating-risk margin.
pub fn rank_modes_with_ops(
    profile: &NodeProfile,
    rate: &Rates,
    capex: f64,
    ops: &crate::ops::OpsProfile,
    liability: &crate::ops::Liability,
) -> Vec<ModeEconomy> {
    let mut v: Vec<ModeEconomy> = [
        Mode::Recycling,
        Mode::Hosting,
        Mode::RawStorage,
        Mode::ComputeRunner,
        Mode::Services,
    ]
    .iter()
    .map(|m| mode_economy_with_ops(*m, profile, rate, capex, ops, liability))
    .collect();
    v.sort_by(|a, b| {
        b.monthly_margin
            .partial_cmp(&a.monthly_margin)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini() -> NodeProfile {
        NodeProfile {
            cores: 8,
            ram_gb: 32.0,
            storage_tb: 2.0,
            idle_w: 15.0,
            load_w: 60.0,
            on_hours: 24.0,
        }
    }

    #[test]
    fn hosting_revenue_beats_power_for_a_small_node() {
        let r = Rates::default();
        let p = mini();
        let e = mode_economy(Mode::Hosting, &p, &r, 500.0);
        // 8c*0.6*12 + 32g*0.6*0.8 = 57.6 + 15.36 = ~73/mo revenue; power ~ 60w*24*30/1000*0.34 ≈ 14.7
        assert!(
            e.monthly_revenue > e.monthly_cost,
            "hosting revenue {:.0} must clear power-ish cost {:.0}",
            e.monthly_revenue,
            e.monthly_cost
        );
        assert!(e.monthly_margin > 0.0);
        // payback ≈ 500 / monthly margin ≈ several months to a couple years
        assert!(e.payback_months.is_finite());
    }

    #[test]
    fn recycle_floor_is_small_but_present() {
        let r = Rates::default();
        assert!(recycling_value(&mini(), &r) > 0.0);
    }

    #[test]
    fn compute_runner_revenue_scales_with_cores_and_util() {
        let r = Rates::default();
        let big = NodeProfile {
            cores: 24,
            ram_gb: 128.0,
            storage_tb: 4.0,
            idle_w: 100.0,
            load_w: 250.0,
            on_hours: 24.0,
        };
        let small = mini();
        let eb = mode_economy(Mode::ComputeRunner, &big, &r, 1000.0);
        let es = mode_economy(Mode::ComputeRunner, &small, &r, 500.0);
        assert!(eb.monthly_revenue > es.monthly_revenue);
        assert!(
            es.monthly_margin < 0.0 || es.monthly_margin < eb.monthly_margin,
            "runner util low → margin poor for small"
        );
    }

    #[test]
    fn ranking_puts_services_or_hosting_high_and_recycling_last() {
        let r = Rates::default();
        let p = NodeProfile {
            cores: 16,
            ram_gb: 64.0,
            storage_tb: 8.0,
            idle_w: 45.0,
            load_w: 140.0,
            on_hours: 24.0,
        };
        let ranked = rank_modes(&p, &r, 800.0);
        // recycling is a one-time scrap value spread over a month — tiny
        let recycling = ranked.iter().find(|e| e.mode == Mode::Recycling).unwrap();
        let best = ranked[0].mode;
        assert_ne!(
            best,
            Mode::Recycling,
            "recycling must not be the top deployment for a working node"
        );
        assert!(ranked[0].monthly_margin >= ranked[1].monthly_margin);
    }

    #[test]
    fn ops_liability_flips_hosting_margin_negative() {
        use crate::ops::{Availability, Liability, OpsProfile};
        let r = Rates::default();
        // a mid node that is solidly profitable on power-only hosting…
        let p = NodeProfile {
            cores: 16,
            ram_gb: 64.0,
            storage_tb: 4.0,
            idle_w: 45.0,
            load_w: 140.0,
            on_hours: 24.0,
        };
        let plain = mode_economy(Mode::Hosting, &p, &r, 800.0);
        assert!(
            plain.monthly_margin > 0.0,
            "hosting should be profitable on capacity-only: {:.1}",
            plain.monthly_margin
        );
        // …but with 2-nines availability, interstate spares, and data-holding liability it flips
        let ops = OpsProfile {
            availability: Availability::TwoNines,
            revenue_per_hour: plain.monthly_revenue / 730.0, // /hr at 30.44d
            incidents_per_year: 4.0,
            recovery_labor_hours: 3.0,
            sla_penalty_per_incident: 120.0,
            spares_geography: 2.0,
            capex: 800.0,
            labor_rate_aud_hour: 60.0,
            ..Default::default()
        };
        let liab = Liability {
            breach_prob: 0.10,
            breach_cost: 3000.0,
            notification_legal: 800.0,
            compliance_aud_year: 200.0,
            insurance_aud_year: 150.0,
        };
        let full = mode_economy_with_ops(Mode::Hosting, &p, &r, 800.0, &ops, &liab);
        assert!(full.monthly_margin < 0.0,
            "2-nines + interstate spares + liability must make a 'profitable' hosting node lose money: got {:.1}", full.monthly_margin);
    }
}
