//! rent_demo — the cost of business: all fleet services priced against the cloud alternatives.
//!
//!   cargo run -q -p tcofold --example rent_demo
//!
//! For every service the fleet actually hosts (fleet.md), prints the cheapest cloud
//! subscription (BinaryLane / DigitalOcean / AWS / Google / Azure) vs our own shared-node
//! operating cost, the delta, and the rent-vs-own verdict. Closes the loop the user asked for:
//! what would it actually cost to rent what we run, per subscription.

use tcofold::rent::{cheapest_provider, fleet_services, fleet_total, rent_vs_own};

fn main() {
    println!("═══ cost of business — rent-vs-own for the services we host ═══");
    println!("(rates SYNTHETIC ~2026 AUD; replace ProviderRates with real invoices)");
    println!();

    // a pool node approximation: 16 vCore, $60/mo power, $900 capex/4y, $40/mo ops
    let (power, capex, life, ops, compute) = (60.0, 900.0, 4.0, 40.0, 16.0);

    let mut cloud_total = 0.0;
    let mut own_total = 0.0;
    for svc in fleet_services() {
        let rv = rent_vs_own(&svc, power, capex, life, ops, compute);
        cloud_total += rv.cloud_best.1;
        own_total += rv.own;
        println!(
            "  {:<12} cloud {:<12} ${:>6.0}/mo   own-share ${:>6.0}/mo   Δ ${:>+6.0}   {}",
            svc.name, rv.cloud_best.0, rv.cloud_best.1, rv.own, rv.delta_monthly, rv.verdict,
        );
    }
    println!();
    println!(
        "  TOTAL cloud shadow bill:  A${:.0}/mo  (${:.0}/yr)",
        cloud_total,
        cloud_total * 12.0
    );
    println!(
        "  TOTAL own-share:          A${:.0}/mo  (${:.0}/yr)",
        own_total,
        own_total * 12.0
    );
    println!("  Business case: owning this fleet saves ~A${:.0}/mo vs renting the same services on the cheapest cloud provider",
        (cloud_total - own_total).max(0.0));

    // fleet-level via fleet_total
    let (c, o, d) = fleet_total(&fleet_services(), power, capex, life, ops, compute);
    println!();
    println!("  [fleet_total check] cloud ${c:.0} own ${o:.0} delta ${d:.0}");
}
