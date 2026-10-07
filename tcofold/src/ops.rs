//! ops — operating-risk / uptime-downtime / maintenance / liability (the user's directive).
//!
//! Providing services (Ptyktos, Tasmanian Cloud) costs more than power + bandwidth. A dead
//! node loses revenue, needs recovery labor, may hit SLA penalties, and holds liability
//! (data breach / loss / compliance / insurance). Build this into the service-mode margins
//! so a node that LOOKS profitable hosting may actually lose money once availability and
//! liability are priced.
//!
//!   downtime_hours/yr  = (1 − availability)·8760
//!   downtime_cost      = (1−A)·annual_revenue + incidents·recovery_labor + sla_penalty
//!   maintenance/yr     = spares_reserve_frac·capex + labor_hrs·labor_rate + firmware_ops
//!   liability_reserve  = breach_prob·(breach_cost + notification_legal) + compliance + insurance
//!   service_tco/mo     = capex/12/ownership_years + power + bandwidth + maintenance/12
//!                        + downtime_cost/12 + liability_reserve/12
//!
//! Closed-form, zero-dep, all rates SYNTHETIC + tainted.

/// Availability class → downtime hours per year.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    TwoNines,   // 0.99   — ~3.65 days/yr down
    ThreeNines, // 0.999  — ~8.77 hr/yr
    FourNines,  // 0.9999 — ~52 min/yr
}

impl Availability {
    pub fn fraction(&self) -> f64 {
        match self {
            Availability::TwoNines => 0.99,
            Availability::ThreeNines => 0.999,
            Availability::FourNines => 0.9999,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Availability::TwoNines => "99%",
            Availability::ThreeNines => "99.9%",
            Availability::FourNines => "99.99%",
        }
    }
    /// downtime hours per year = (1 − A)·8760
    pub fn downtime_hours_yearly(&self) -> f64 {
        (1.0 - self.fraction()) * 8760.0
    }
}

/// Equipment / ops profile feeding the availability and maintenance model.
#[derive(Debug, Clone)]
pub struct OpsProfile {
    pub availability: Availability,
    pub annual_service_revenue: f64, // what the running service earns in a year
    pub revenue_per_hour: f64,       // annual_revenue / 8760 (uses revenue, not margin)
    pub incidents_per_year: f64,
    pub recovery_labor_hours: f64, // per incident
    pub sla_penalty_per_incident: f64,
    /// spare-parts geography: 1.0 = local spares, >1 = must ship interstate (longer MTTR)
    pub spares_geography: f64,
    /// maintenance: spares reserve as a fraction of capex + labor
    pub capex: f64,
    pub spares_reserve_frac: f64,
    pub labor_rate_aud_hour: f64,
    pub firmware_ops_aud_year: f64,
}

impl Default for OpsProfile {
    fn default() -> Self {
        Self {
            availability: Availability::ThreeNines,
            annual_service_revenue: 0.0,
            revenue_per_hour: 0.0,
            incidents_per_year: 2.0,
            recovery_labor_hours: 2.0,
            sla_penalty_per_incident: 0.0,
            spares_geography: 1.0,
            capex: 800.0,
            spares_reserve_frac: 0.03,
            labor_rate_aud_hour: 60.0,
            firmware_ops_aud_year: 50.0,
        }
    }
}

/// Expected annual downtime cost: lost revenue + recovery labor + SLA.
pub fn downtime_cost_yearly(ops: &OpsProfile) -> f64 {
    let lost_revenue =
        ops.revenue_per_hour * ops.availability.downtime_hours_yearly() * ops.spares_geography; // longer MTTR when spares must ship
    let recovery = ops.incidents_per_year * ops.recovery_labor_hours * ops.labor_rate_aud_hour;
    let sla = ops.incidents_per_year * ops.sla_penalty_per_incident;
    lost_revenue + recovery + sla
}

/// Annual maintenance: spares reserve + labor + firmware/ops.
pub fn maintenance_yearly(ops: &OpsProfile) -> f64 {
    ops.spares_reserve_frac * ops.capex
        + ops.incidents_per_year * ops.recovery_labor_hours * ops.labor_rate_aud_hour
        + ops.firmware_ops_aud_year
}

/// Liability reserve (relevant when hosting Ptyktos / TC services / data-hoarding).
#[derive(Debug, Clone, Default)]
pub struct Liability {
    pub breach_prob: f64, // annual probability of a data breach / loss incident
    pub breach_cost: f64, // cost of a breach (exfil/restore/forensics)
    pub notification_legal: f64, // AU Notifiable Data Breaches + legal counsel
    pub compliance_aud_year: f64, // e.g. ISMS / audit / records
    pub insurance_aud_year: f64,
}

impl Liability {
    pub fn reserve_yearly(&self) -> f64 {
        self.breach_prob * (self.breach_cost + self.notification_legal)
            + self.compliance_aud_year
            + self.insurance_aud_year
    }
}

/// Full monthly service operating cost: maintenance + downtime + liability + (optionally power).
pub fn operating_cost_monthly(
    ops: &OpsProfile,
    liability: &Liability,
    power_monthly: f64,
    bandwidth_monthly: f64,
) -> f64 {
    power_monthly
        + bandwidth_monthly
        + maintenance_yearly(ops) / 12.0
        + downtime_cost_yearly(ops) / 12.0
        + liability.reserve_yearly() / 12.0
}

/// True monthly margin for a service-mode node — revenue minus operating cost incl. downtime
/// + liability. If negative, the node is not economical as a service.
pub fn service_margin(
    revenue_monthly: f64,
    ops: &OpsProfile,
    liability: &Liability,
    power_monthly: f64,
    bandwidth_monthly: f64,
) -> f64 {
    revenue_monthly - operating_cost_monthly(ops, liability, power_monthly, bandwidth_monthly)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn availability_downtime_hours() {
        assert!((Availability::TwoNines.downtime_hours_yearly() - 87.6).abs() < 0.1);
        assert!((Availability::ThreeNines.downtime_hours_yearly() - 8.76).abs() < 0.1);
        assert!((Availability::FourNines.downtime_hours_yearly() - 0.876).abs() < 0.01);
    }

    #[test]
    fn downtime_cost_uses_revenue_per_hour_and_geo() {
        let ops = OpsProfile {
            availability: Availability::ThreeNines,
            revenue_per_hour: 10.0, // ~A$87.6k/yr service
            incidents_per_year: 2.0,
            recovery_labor_hours: 2.0,
            sla_penalty_per_incident: 50.0,
            spares_geography: 2.0, // interstate spares → longer MTTR
            labor_rate_aud_hour: 60.0,
            ..Default::default()
        };
        // lost revenue = 8.76h*$10*2geo = $175 ; recovery 2*2*60=240 ; sla 2*50=100 → 515
        let c = downtime_cost_yearly(&ops);
        assert!((c - (175.2 + 240.0 + 100.0)).abs() < 0.5, "got {c}");
    }

    #[test]
    fn maintenance_has_spares_and_labor() {
        let force_downtime = 0.0;
        assert_eq!(force_downtime, 0.0);
        let ops = OpsProfile {
            capex: 1000.0,
            spares_reserve_frac: 0.05,
            incidents_per_year: 3.0,
            recovery_labor_hours: 1.0,
            labor_rate_aud_hour: 50.0,
            firmware_ops_aud_year: 40.0,
            ..Default::default()
        };
        // 50 spares + 3*1*50 labor + 40 ops = 240
        let m = maintenance_yearly(&ops);
        assert!((m - (50.0 + 150.0 + 40.0)).abs() < 1e-6, "got {m}");
    }

    #[test]
    fn liability_reserve_sums_expected_cost() {
        let l = Liability {
            breach_prob: 0.02,
            breach_cost: 5000.0,
            notification_legal: 1500.0,
            compliance_aud_year: 300.0,
            insurance_aud_year: 200.0,
        };
        // 0.02*(6500) + 300 + 200 = 630
        let r = l.reserve_yearly();
        assert!((r - 630.0).abs() < 1e-6, "got {r}");
    }

    #[test]
    fn high_liability_flips_hosting_unprofitable() {
        // revenue 100/mo, but downtime+liability eat it
        let ops = OpsProfile {
            availability: Availability::TwoNines, // 3.65 days down
            revenue_per_hour: 5.0,                // ~43.8k/yr
            capex: 900.0,
            spares_reserve_frac: 0.06,
            incidents_per_year: 4.0,
            recovery_labor_hours: 3.0,
            sla_penalty_per_incident: 100.0,
            ..Default::default()
        };
        let liab = Liability {
            breach_prob: 0.08,
            breach_cost: 4000.0,
            notification_legal: 1000.0,
            compliance_aud_year: 240.0,
            insurance_aud_year: 160.0,
        };
        let power = 15.0; // mo
        let bw = 25.0;
        let margin = service_margin(100.0, &ops, &liab, power, bw);
        assert!(
            margin < 0.0,
            "high-liability 99% node hosting $100/mo must lose money, got {margin:.2}"
        );
    }
}
