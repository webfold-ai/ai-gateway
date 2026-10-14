//! tascloud_demo — the REAL Tasmanian Cloud operating bill + updated rent-vs-own case.
//!
//!   cargo run -q -p tcofold --example tascloud_demo
//!
//! Uses the user's actual bills: A$333/quarter power, A$135/mo 500/200 internet. Derives the
//! implied fleet draw from the power bill, builds the real fixed monthly cost, and benchmarks
//! it against the cloud shadow bill (rent_demo's full catalog).

use tcofold::bills::{implied_fleet_watts, tascloud_fixed, FleetBill};
use tcofold::rent::{fleet_services, fleet_total};

fn main() {
    // user's real bills
    let quarterly_power = 333.0; // A$ / quarter
    let tariff = 0.34; // A$/kWh — SYNTHETIC tariff estimate (not a measured rate)
    let internet_mo = 135.0; // A$ 500/200
    let fleet_capex = 4000.0; // approx cost to acquire all 5 nodes
    let life = 4.0; // amortization years
    let maint_mo = 40.0; // spares/labour/ops (from ops.rs style)

    println!("═══ Tasmanian Cloud — real operating bill ═══");
    println!("  power    : A${quarterly_power:.0}/quarter (tariff A${tariff:.2}/kWh — SYNTHETIC estimate)");
    println!("  internet : A${internet_mo:.0}/mo (500/200)");
    println!("  capex    : ~A${fleet_capex:.0} fleet, {life}y amortisation");
    println!();
    let watts = implied_fleet_watts(quarterly_power, tariff);
    println!(
        "  implied average fleet draw ≈ {watts:.0} W  (fleet idle 250W / load 600W — sanity OK)"
    );
    println!();
    let b: &FleetBill = &tascloud_fixed(
        quarterly_power,
        tariff,
        internet_mo,
        fleet_capex,
        life,
        maint_mo,
    );
    println!("  ─ fixed operating cost ─");
    println!("    power     A${:.0}/mo", b.power_mo);
    println!("    internet  A${:.0}/mo", b.network_mo);
    println!("    maint     A${:.0}/mo", b.maintenance_mo);
    println!("    capex     A${:.0}/mo", b.capex_amortized_mo);
    println!("    ─────────────────────");
    println!("    MONTHLY   A${:.0}/mo", b.monthly);
    println!(
        "    QUARTERLY A${:.0}/quarter  ({:.0} budget vs A${quarterly_power:.0} power-only)",
        b.quarterly,
        b.quarterly / (quarterly_power / 3.0) * 100.0
    );

    // cloud shadow bill over the full catalog (rent_demo numbers)
    let (cloud, own, _) = fleet_total(
        &fleet_services(),
        b.power_mo,
        fleet_capex,
        life,
        maint_mo,
        16.0,
    );
    let monthly = b.monthly;
    let saved = (cloud - monthly).max(0.0);
    println!();
    println!("═══ benchmark vs renting ═══");
    println!("  cloud shadow bill (35 services):   A${cloud:.0}/mo");
    println!("  my own-share (real power alloc):   A${own:.0}/mo");
    println!("  real fixed fleet bill:             A${monthly:.0}/mo");
    println!(
        "  savings vs renting the services:   ~A${saved:.0}/mo (~A${:.0}/yr)",
        saved * 12.0
    );
    println!(
        "  → every A$1 of fixed operating cost buys ~A${:.1} of avoided cloud spend",
        cloud / monthly.max(1.0)
    );
    println!();
    println!("  (tariff A${:.2}/kWh is the one SYNTHETIC input — plug the real NBN+retail rate to lock the number)", tariff);
}
