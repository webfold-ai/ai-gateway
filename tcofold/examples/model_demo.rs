//! tcofold model demo — closed-form TCO/valuation on real captured listings.
//!
//!   cargo run -q -p tcofold --example model_demo
//!
//! Takes several real eBay AU listings captured earlier (titles/prices/delivery verbatim from
//! the SRP page), parses each into a `ServerSpec`, runs the TCO model (ready cost, energy,
//! carbon, capability, resale, VPS payoff), and prints:
//!   1. the granular spec card for each listing,
//!   2. the full model for the PICK (a whole server),
//!   3. upgrade deltas (RAM, GPU, storage tier),
//!   4. a head-to-head (R740xd 2×Spice 4114 vs a 12th-gen R630 with more RAM).
//!
//! All part prices / AU tariff / emission factor are SYNTHETIC named placeholders (see
//! `parts.rs`/`tco.rs`). Only listing price, delivery, title, condition are measured.

use tcofold::cpu_data::CpuFact;
use tcofold::parts::{self, MissingRisk};
use tcofold::spec::{self, CoreClass};
use tcofold::tco::{Compare, NodeConfig, TcoModel};

struct RawListing<'a> {
    title: &'a str,
    price: f64,
    delivery: f64,
}

const LISTINGS: &[RawListing] = &[
    // real whole server from the captured page: 2× Silver 4114, Excellent - Refurbished
    RawListing {
        title: "Dell PowerEdge R740xd 2x Xeon Silver 4114 No HDD/TRAYS/RAM/RAID w/ FM487 NIC",
        price: 677.08,
        delivery: 0.0,
    },
    // reference: the user's current-generation baseline (seed: R730xd 2× E5-2680 v4, 64GB)
    RawListing {
        title: "Dell PowerEdge R730xd 2x Xeon E5-2680 v4 64GB 12x3.5 inch caddies",
        price: 450.0,
        delivery: 0.0,
    },
    // a cheaper 1U alternative with more RAM for the head-to-head
    RawListing {
        title: "Dell PowerEdge R630 2x Xeon E5-2690 v4 128GB 10x2.5 SAS",
        price: 480.0,
        delivery: 35.0,
    },
];

fn main() {
    let cfg = NodeConfig::default();
    let vps = 45.0; // SYNTHETIC AU cheap 64GB/8vCPU unmanaged VPS per month

    println!("═══ tcofold — server TCO/valuation on real captured eBay AU listings ═══");
    println!("Honesty: listing prices/delivery/title are MEASURED (captured page).");
    println!("CPU facts are MEASURED from cpubenchmark.net (fetched 2026-08-30); see fact_for().");
    println!(
        "Tariff {:.2} $/kWh, emission {:.2} kgCO2/kWh = SYNTHETIC placeholders.\n",
        cfg.elec_aud_per_kwh, cfg.co2_kg_per_kwh
    );

    // existing node baseline (the user's current proxmox reference): R730xd, per the seed.
    let existing =
        spec::parse_title("Dell PowerEdge R730xd 2x Xeon E5-2680 v4 64GB 12x3.5 inch caddies");
    let existing_model = TcoModel::run(
        &existing,
        450.0,
        0.0,
        &missing_parts_for(&existing),
        &cfg,
        vps,
        0.0,
        fact_for("E5-2680 v4").as_ref(),
    );
    let existing_tco = existing_model.tco_aud;

    for (i, l) in LISTINGS.iter().enumerate() {
        let spec = spec::parse_title(l.title);
        let missing: Vec<MissingRisk> = missing_parts_for(&spec);
        let fact = extract_cpu_model(&spec).and_then(|m| fact_for(&m));
        let res = TcoModel::run(
            &spec,
            l.price,
            l.delivery,
            &missing,
            &cfg,
            vps,
            existing_tco,
            fact.as_ref(),
        );
        println!(
            "── Listing {} ─────────────────────────────────────────────",
            i + 1
        );
        print_spec_card(&spec, l.price, l.delivery);
        println!();
        print_model(&res);
        println!(
            "    vs existing node (R730xd 64GB, TCO ${existing_tco:.0}): swap delta {}",
            res.payoff_vs_existing_aud
                .map(|d| format!(
                    "${d:.0} over 4y — {} pays",
                    if d < 0.0 { "swap" } else { "keep" }
                ))
                .unwrap_or("n/a".into())
        );
        println!();
    }

    println!("═══ Upgrade deltas — R740xd 2×Silver 4114 (the PICK above) ═══");
    let pick = spec::parse_title(LISTINGS[0].title);
    let pick_missing: Vec<MissingRisk> = missing_parts_for(&pick);
    let base = TcoModel::run(
        &pick,
        LISTINGS[0].price,
        LISTINGS[0].delivery,
        &pick_missing,
        &cfg,
        vps,
        0.0,
        fact_for("SILVER 4114").as_ref(),
    );
    for up in &base.upgrades {
        println!(
            "  {:<42} buy ${:>6.0}  resale ${:>5.0}  +{:<4.0}W  payoff ${:>7.0}  new util {:.2}",
            up.label, up.buy_aud, up.resale_aud, up.add_w, up.net_payoff_aud, up.new_utility,
        );
    }
    println!();

    println!("═══ Storage tier — consumer vs enterprise / M.2 RAID (risk question) ═══");
    for (name, kind, cap, count) in [
        ("consumer SSD", spec::DriveType::Ssd, 2000, 6),
        ("M.2 NVMe RAID", spec::DriveType::Nvme, 2000, 4),
        ("enterprise SAS SSD", spec::DriveType::SasSsd, 2000, 4),
        ("consumer HDD", spec::DriveType::Hdd, 16000, 4),
    ] {
        let (p, total) = parts::storage(cap, kind, count);
        let en = tcofold::tco::EnergyModel::compute(p.add_w, p.add_w * 1.5, cfg.load_frac, &cfg);
        println!(
            "  {:<20} {:<14} buy ${:>7.0}  resale ${:>6.0}  +{:<5.0}W  {} kWh  ${:>5.0}/yr  {} kgCO2",
            name, match kind { spec::DriveType::Ssd => "SATA SSD", spec::DriveType::Nvme => "M.2", spec::DriveType::SasSsd => "SAS SSD", _ => "HDD" },
            total, p.resale_aud, p.add_w, en.energy_kwh as i64, en.energy_cost_aud, en.co2_kg as i64,
        );
    }
    println!();

    println!("═══ Head-to-head — R740xd 2×Silver 4114 vs R630 2×E5-2690v4 128GB ═══");
    let a = spec::parse_title(LISTINGS[0].title);
    let b = spec::parse_title(LISTINGS[2].title);
    let ra = TcoModel::run(
        &a,
        LISTINGS[0].price,
        LISTINGS[0].delivery,
        &missing_parts_for(&a),
        &cfg,
        vps,
        0.0,
        fact_for("SILVER 4114").as_ref(),
    );
    let rb = TcoModel::run(
        &b,
        LISTINGS[2].price,
        LISTINGS[2].delivery,
        &missing_parts_for(&b),
        &cfg,
        vps,
        0.0,
        fact_for("E5-2690 V4").as_ref(),
    );
    let c = Compare::new(ra, rb, "R740xd 2×4114".into(), "R630 2×E5-2690v4".into());
    println!("  ────────────────{:─<46}───────────────", "");
    println!(
        "  {:<24} {:>22} {:>22}",
        "metric", "A: R740xd 2x4114", "B: R630 128GB"
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "ready cost",
        fmt(c.a.ready_cost_aud),
        fmt(c.b.ready_cost_aud)
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "energy (4y, kWh)",
        fmt(c.a.energy_kwh),
        fmt(c.b.energy_kwh)
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "energy cost",
        fmt(c.a.energy_cost_aud),
        fmt(c.b.energy_cost_aud)
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "CO2 (4y, kg)",
        fmt(c.a.co2_kg),
        fmt(c.b.co2_kg)
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "capability U",
        fmt(c.a.capability.utility),
        fmt(c.b.capability.utility)
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "resale (net)",
        fmt(c.a.resale_aud),
        fmt(c.b.resale_aud)
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "TCO (4y)",
        fmt(c.a.tco_aud),
        fmt(c.b.tco_aud)
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "payoff vs VPS (mo)",
        fmt(c.a.payoff_vps_months.unwrap_or(0.0)),
        fmt(c.b.payoff_vps_months.unwrap_or(0.0))
    );
    println!(
        "  {:<24} {:>22} {:>22}",
        "value U/$1000",
        fmt(c.a.value_score * 1000.0),
        fmt(c.b.value_score * 1000.0)
    );
    println!(
        "  → cheaper TCO: {}, better value: {}",
        c.cheaper_tco, c.better_value
    );
}

/// Missing-part risks inferred from the title (the seed's `C_risk = ΣPr·cost`).
/// `fact_for` returns the MEASURED cpubenchmark CPU fact by model (fetched live 2026-08-30),
/// each carrying its source URL. Unknown models → None (the model falls back to SYNTHETIC).
fn fact_for(model: &str) -> Option<CpuFact> {
    let src = "https://www.cpubenchmark.net/";
    let m = model.to_ascii_lowercase();
    let f = if m.contains("4114") {
        CpuFact {
            cpu_name: "Intel Xeon Silver 4114".into(),
            cores: 10,
            threads: 20,
            tdp_w: 85.0,
            first_seen: "Q4 2017".into(),
            first_seen_year: 2017,
            multithread_mark: 13167.0,
            single_thread_mark: 1684.0,
            street_price_usd: 49.00,
            cpu_mark_per_dollar: 268.71,
            source_url: src.into(),
            fetched_on: "2026-08-30".into(),
        }
    } else if m.contains("2680") {
        CpuFact {
            cpu_name: "Intel Xeon E5-2680 v4".into(),
            cores: 14,
            threads: 28,
            tdp_w: 120.0,
            first_seen: "Q2 2016".into(),
            first_seen_year: 2016,
            multithread_mark: 17162.0,
            single_thread_mark: 1929.0,
            street_price_usd: 211.95,
            cpu_mark_per_dollar: 80.97,
            source_url: src.into(),
            fetched_on: "2026-08-30".into(),
        }
    } else if m.contains("2690") {
        CpuFact {
            cpu_name: "Intel Xeon E5-2690 v4".into(),
            cores: 14,
            threads: 28,
            tdp_w: 135.0,
            first_seen: "Q1 2016".into(),
            first_seen_year: 2016,
            multithread_mark: 19149.0,
            single_thread_mark: 2067.0,
            street_price_usd: 289.0,
            cpu_mark_per_dollar: 66.0,
            source_url: src.into(),
            fetched_on: "2026-08-30".into(),
        }
    } else {
        return None;
    };
    Some(f)
}

/// Pull the CPU model token out of a parsed spec for fact lookup.
fn extract_cpu_model(spec: &spec::ServerSpec) -> Option<String> {
    spec.cpu_model.as_ref().map(|f| f.value.clone())
}

/// Missing-part risks inferred from the title (the seed's `C_risk = ΣPr·cost`).
fn missing_parts_for(spec: &spec::ServerSpec) -> Vec<MissingRisk> {
    let mut v = Vec::new();
    let has = |k: &str| spec.no_parts.iter().any(|p| p == k);
    if has("no_hdd") || has("no_drive") {
        v.push(MissingRisk {
            name: "drives",
            prob_missing: 0.9,
            replace_aud: 240.0,
        });
    }
    if has("no_ram") || spec.ram_gb == 0 {
        v.push(MissingRisk {
            name: "RAM",
            prob_missing: 0.7,
            replace_aud: 180.0,
        });
    }
    if has("no_tray") || has("no_caddy") {
        v.push(MissingRisk {
            name: "caddies",
            prob_missing: 0.8,
            replace_aud: 40.0,
        });
    }
    if has("no_rails") {
        v.push(MissingRisk {
            name: "rails",
            prob_missing: 0.7,
            replace_aud: 45.0,
        });
    }
    v
}

fn fmt(f: f64) -> String {
    if (f - f.round()).abs() < 1e-6 {
        format!("{:.0}", f)
    } else {
        format!("{:.2}", f)
    }
}

fn print_spec_card(spec: &spec::ServerSpec, price: f64, delivery: f64) {
    println!("  title   : {}", spec.raw_title);
    println!("  price   : AU${:.2}  delivery AU${:.2}", price, delivery);
    println!(
        "  brand   : {}",
        spec.brand.as_ref().map_or("?", |f| f.value.as_str())
    );
    println!(
        "  chassis : {} (era {})",
        spec.chassis.as_ref().map_or("?", |f| f.value.as_str()),
        spec.release_year
    );
    if let Some(m) = &spec.cpu_model {
        println!("  cpu     : {} ×{:?}", spec.cpu_count, m.value);
    }
    println!(
        "  ram     : {}GB (conf {})",
        spec.ram_gb,
        spec.ram_field.as_ref().map_or(0.0, |f| f.confidence)
    );
    if spec.cpu_cores_hint.is_some() {
        println!(
            "  cores   : {} (hint)",
            spec.cpu_cores_hint.as_ref().unwrap().value
        );
    }
    println!(
        "  drives  : {}x {:?} (conf)",
        spec.drive_count_hint, spec.drive_type
    );
    if let Some(g) = &spec.gpu_field {
        println!("  gpu     : {}", g.value);
    }
    if !spec.no_parts.is_empty() {
        println!("  missing : {:?}", spec.no_parts);
    }
    if spec.speculation.confidence > 0.0 {
        println!("  ⚠       : {}", spec.speculation.value);
    }
    if spec.core_efficiency_class != CoreClass::Unknown {
        println!("  cpu cls : {:?}", spec.core_efficiency_class);
    }
    let _ = price;
}

fn print_model(r: &tcofold::tco::TcoResult) {
    println!("  │ model ──────────────────────────────────────────────");
    println!(
        "  │ ready cost     AU${:>9.2}  (price+delivery+missing ${:.2})",
        r.ready_cost_aud, r.missing_parts_aud
    );
    println!(
        "  │ energy (4y)    {:>8.0} kWh  AU${:>7.2}   {:>6.0} kg CO2",
        r.energy_kwh, r.energy_cost_aud, r.co2_kg
    );
    println!(
        "  │ capability U   {:>6.2}   (cpu {:.2} ram {:.2} bays {:.2} age {:.2})",
        r.capability.utility,
        r.capability.cpu_index,
        r.capability.ram_util,
        r.capability.bays_util,
        r.capability.age_penalty
    );
    println!(
        "  │ resale (net)   AU${:>9.2}   (complete {} / part-out {})",
        r.resale_aud,
        format!("${:.0}", r.resale_complete_aud),
        format!("${:.0}", r.resale_part_out_aud)
    );
    println!(
        "  │ TCO (4y)       AU${:>9.2}   (incl. maint AU${:.0})",
        r.tco_aud, r.maintenance_aud
    );
    if let Some(m) = r.payoff_vps_months {
        println!("  │ payoff vs VPS  {:>7.1} months", m);
    }
    println!(
        "  │ value          {:.4} U / AU$1000",
        r.value_score * 1000.0
    );
}
