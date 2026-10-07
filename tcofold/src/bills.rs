//! bills — the REAL Tasmanian Cloud operating cost (the user's actual bills).
//!
//!   power    : A$333 / quarter
//!   internet : A$135 / mo for 500/200
//!
//! Derives from the power bill the implied continuous average watts across the fleet (useful
//! as a sanity check against the real node specs), then builds the fixed monthly cost and
//! recomputes the rent-vs-own business case against what the user ACTUALLY pays — not the
//! earlier SYNTHETIC $60 power + $40 ops guess.

/// Real power draw for the 5-node fleet (from tcofold/data/fleet.md 2026-08-30, idle/load).
pub const FLEET_IDLE_W: f64 = 250.0; // twnhost1 90 + host2 60 + host3 70 + mini1 15 + mini2 15
pub const FLEET_LOAD_W: f64 = 600.0; // all under the 30+ services load

/// Power bill derived from the quarterly amount + tariff.
#[derive(Debug, Clone)]
pub struct PowerBill {
    pub quarterly_aud: f64,
    pub tariff_aud_per_kwh: f64, // SYNTHETIC ~2026 AU (label: not measured unless set)
    pub monthly_aud: f64,
    pub monthly_kwh: f64,
    /// implied continuous average watts across the fleet: monthly_kwh / 730 h
    pub implied_avg_w: f64,
}

impl PowerBill {
    /// from quarterly amount (A$333) and tariff. `months = 3` for a quarter.
    pub fn from_quarterly(quarterly_aud: f64, tariff_aud_per_kwh: f64) -> Self {
        let monthly_aud = quarterly_aud / 3.0;
        let monthly_kwh = monthly_aud / tariff_aud_per_kwh;
        let hours_monthly = 30.44 * 24.0; // avg hours in a month
        let implied_avg_w = monthly_kwh / hours_monthly * 1000.0;
        Self {
            quarterly_aud,
            tariff_aud_per_kwh,
            monthly_aud,
            monthly_kwh,
            implied_avg_w,
        }
    }
}

/// Network bill — fixed monthly for the 500/200 link.
#[derive(Debug, Clone)]
pub struct NetworkBill {
    pub plan: &'static str,
    pub monthly_aud: f64,
}

/// The full real fixed monthly cost of running the fleet for services.
#[derive(Debug, Clone)]
pub struct FleetBill {
    pub power_mo: f64,
    pub network_mo: f64,
    pub maintenance_mo: f64, // spares/labour (from ops.rs ~ maintenance_yearly/12)
    pub capex_amortized_mo: f64, // total fleet purchase / (life_years*12)
    pub monthly: f64,
    pub quarterly: f64,
    pub annual: f64,
}

impl FleetBill {
    pub fn new(
        power_mo: f64,
        network_mo: f64,
        maintenance_mo: f64,
        capex_amortized_mo: f64,
    ) -> Self {
        let monthly = power_mo + network_mo + maintenance_mo + capex_amortized_mo;
        Self {
            power_mo,
            network_mo,
            maintenance_mo,
            capex_amortized_mo,
            monthly,
            quarterly: monthly * 3.0,
            annual: monthly * 12.0,
        }
    }
}

/// Build the real TC fixed bill from the user's figures.
/// `capex_total` = what the whole fleet cost to acquire, `life_years` = amortization.
pub fn tascloud_fixed(
    quarterly_power: f64,
    tariff: f64,
    internet_mo: f64,
    capex_total: f64,
    life_years: f64,
    maintenance_mo: f64,
) -> FleetBill {
    let pw = PowerBill::from_quarterly(quarterly_power, tariff);
    let amortized_capex = capex_total / (life_years * 12.0);
    FleetBill::new(pw.monthly_aud, internet_mo, maintenance_mo, amortized_capex)
}

/// The implied average fleet draw — label the model's tariff (SYNTHETIC unless user-set).
pub fn implied_fleet_watts(quarterly_power: f64, tariff: f64) -> f64 {
    PowerBill::from_quarterly(quarterly_power, tariff).implied_avg_w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarterly_to_monthly_and_implied() {
        // 333/quarter at 0.34 → 111/mo → 111/0.34 = 326.5 kWh/mo → 326.5/730h ≈ 447 W
        let p = PowerBill::from_quarterly(333.0, 0.34);
        assert!((p.monthly_aud - 111.0).abs() < 1e-9);
        assert!((p.monthly_kwh - (111.0 / 0.34)).abs() < 0.01);
        assert!(
            (p.implied_avg_w - 447.0).abs() < 10.0,
            "got {:.0} W",
            p.implied_avg_w
        );
        // matches the real fleet: ~450 W avg sits between idle 250 and load 600
        assert!(p.implied_avg_w > FLEET_IDLE_W && p.implied_avg_w < FLEET_LOAD_W);
    }

    #[test]
    fn fleet_bill_sums_and_scales() {
        let b = FleetBill::new(111.0, 135.0, 40.0, 83.0); // power+net+maint+amortized
        assert!((b.monthly - 369.0).abs() < 1e-9);
        assert!((b.quarterly - 1107.0).abs() < 1e-9);
        assert!((b.annual - 4428.0).abs() < 1e-9);
    }

    #[test]
    fn real_business_case_still_wins_vs_rent() {
        // real fixed monthly ~ $369 vs the 35-service cloud shadow bill ~$1043 → big save
        let real = tascloud_fixed(333.0, 0.34, 135.0, 4000.0, 4.0, 40.0);
        let cloud_shadow_35 = 1043.0; // from rent_demo with the full catalog
        assert!(
            real.monthly < cloud_shadow_35,
            "owning at {:.0}/mo must beat renting at {:.0}/mo",
            real.monthly,
            cloud_shadow_35
        );
    }
}
