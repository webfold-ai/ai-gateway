//! The closed-form TCO/valuation model (seed equations).
//!
//!   C_ready, C_energy, R_future = R_cur·(1−d)^H, C_net, U = Σw·z, part-out bundle,
//!   V = U / C_net, and the upgrade delta (add RAM/CPU/GPU/storage → recompute).
//! No gradients, no learning — parameters are named and tainted where synthetic.

use crate::parts::{self, Part};
use crate::spec::{CoreClass, ServerSpec};

/// Static grid assumptions (AUD 2026 AU). Every number here is a SYNTHETIC named constant
/// until the user supplies measured values — the model is structured so they slot in.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    pub elec_aud_per_kwh: f64,
    pub co2_kg_per_kwh: f64, // AU grid factor, 2026
    pub idle_w: f64,
    pub load_w: f64,
    pub load_frac: f64, // u — fraction of time under load
    pub maintenance_aud_yr_hardware: f64,
    pub horizon_years: f64,
    pub depreciation_rate: f64, // d — annual, hardware
    pub salvage_floor_aud: f64,
    /// discount rate r for the energy integral (e^{−rt}); 0 → simple sum
    pub discount_rate: f64,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            elec_aud_per_kwh: 0.34, // SYNTHETIC AU residential~small-biz rate
            co2_kg_per_kwh: 0.42,   // SYNTHETIC AU grid factor 2026
            idle_w: 180.0,
            load_w: 320.0,
            load_frac: 0.25,
            maintenance_aud_yr_hardware: 60.0,
            horizon_years: 4.0,
            depreciation_rate: 0.14,
            salvage_floor_aud: 150.0,
            discount_rate: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnergyModel {
    pub energy_kwh: f64,
    pub energy_cost_aud: f64,
    pub co2_kg: f64,
    pub tainted: bool,
}

impl EnergyModel {
    pub fn compute(idle_w: f64, load_w: f64, u: f64, cfg: &NodeConfig) -> Self {
        // P_avg = P_idle·(1−u) + P_load·u ; kWh · π over H clock-hours, discounted if r>0.
        let avg_kw = (idle_w * (1.0 - u) + load_w * u) / 1000.0;
        let hours = cfg.horizon_years * 8760.0;
        let energy_kwh = if cfg.discount_rate > 0.0 {
            avg_kw * hours * (1.0 - (-cfg.discount_rate * cfg.horizon_years).exp())
                / (cfg.discount_rate * cfg.horizon_years)
        } else {
            avg_kw * hours
        };
        Self {
            energy_kwh,
            energy_cost_aud: energy_kwh * cfg.elec_aud_per_kwh,
            co2_kg: energy_kwh * cfg.co2_kg_per_kwh,
            tainted: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Capability {
    pub cpu_index: f64, // cores·efficiency z-score 0..1 (binormalised)
    pub ram_gb: f64,
    pub ram_util: f64, // 1 − e^{−R/R0} (diminishing returns, seed §3)
    pub bays_util: f64,
    pub storage_tb: f64,
    pub gpu: f64, // 0/1
    pub net_score: f64,
    pub age_penalty: f64, // e^{−λ_s·A_server}·e^{−λ_c·A_CPU} (seed §3)
    pub utility: f64,     // Σ w·(each z 0..1) → 0..1
}

/// Capability weighting for a virtualisation/storage homelab (seed's example weights).
/// The normalisation anchors come from the R730xd baseline per the seed doc.
/// When a real `CpuFact` is present it supplies cores/MT/year/TDP (measured); otherwise
/// the SYNTHETIC class fallbacks are used.
pub fn capability(
    spec: &ServerSpec,
    _cpu_benchmark_cores: f64,
    _existing_ram_gb: f64,
    base_cap: &CapabilityAnchor,
    fact: Option<&crate::cpu_data::CpuFact>,
) -> Capability {
    let cores = spec
        .cpu_cores_hint
        .as_ref()
        .and_then(|c| c.value.parse::<f64>().ok())
        .or_else(|| fact.map(|f| f.cores as f64))
        .unwrap_or_else(|| {
            typical_cores(spec.core_efficiency_class) * spec.cpu_count.max(1) as f64
        });
    let eff = spec.core_efficiency_class.efficiency();
    // real measured multithread score beats the cores×efficiency heuristic when present
    let cpu_index = if let Some(mt) = fact.map(|f| f.multithread_mark).filter(|m| *m > 0.0) {
        (mt / base_cap.max_cpu_mark).clamp(0.0, 1.0)
    } else {
        (cores * eff / base_cap.max_cpu_index).clamp(0.0, 1.0)
    };
    let ram_gb = spec.ram_gb as f64;
    let ram_util = 1.0 - (-ram_gb / base_cap.ram_r0).exp();
    let bays_util = if spec.drive_count_hint > 0 {
        (spec.drive_count_hint as f64 / base_cap.max_bays).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let gpu = if spec.has_gpu { 1.0 } else { 0.0 };
    let net_score = 0.9; // 10GbE-era assumption on modern chassis; SYNTHETIC
                         // age penalty — seed: stability = e^{−λ_s·A}. λ_s=0.06 & λ_c=0.02 per year. The CPU's
                         // real first-seen year (when the fact is present) replaces the chassis era heuristic.
    let cpu_year = fact
        .map(|f| f.first_seen_year)
        .filter(|y| *y > 0)
        .unwrap_or(spec.release_year);
    let age_server = (2026.0 - spec.release_year as f64).max(0.0);
    let age_cpu = (2026.0 - cpu_year as f64).max(0.0);
    let age_penalty = (-0.06 * age_server).exp() * (-0.02 * age_cpu).exp();

    let utility = 0.30 * cpu_index
        + 0.20 * ram_util
        + 0.15 * bays_util
        + 0.10
            * if spec.storage_tb_for_score() > 0 {
                1.0
            } else {
                0.0
            }
        + 0.10 * gpu
        + 0.10 * net_score
        + 0.05 * age_penalty;

    Capability {
        cpu_index,
        ram_gb,
        ram_util,
        bays_util,
        storage_tb: spec.drive_count_hint as f64,
        gpu,
        net_score,
        age_penalty,
        utility,
    }
}

#[derive(Debug, Clone)]
pub struct CapabilityAnchor {
    pub max_cpu_index: f64,
    pub ram_r0: f64,
    pub max_bays: f64,
    /// reference multithread mark for normalising a measured `CpuFact` (0..1)
    pub max_cpu_mark: f64,
}
impl Default for CapabilityAnchor {
    fn default() -> Self {
        Self {
            max_cpu_index: 84.0,
            ram_r0: 192.0,
            max_bays: 24.0,
            max_cpu_mark: 40000.0,
        }
    }
}

/// Resale model — complete-server comps vs part-out, seed's `R_bundle = min(...)`.
#[derive(Debug, Clone)]
pub struct Resale {
    pub complete_aud: f64,
    pub part_out_aud: f64,
    pub net_aud: f64, // min, minus disassembly/fees/outbound
    pub uses_parts: Vec<String>,
    pub tainted: bool,
}

/// The full model output for one listing+config.
#[derive(Debug, Clone)]
pub struct TcoResult {
    pub ready_cost_aud: f64,
    pub missing_parts_aud: f64,
    pub energy_kwh: f64,
    pub energy_cost_aud: f64,
    pub co2_kg: f64,
    pub capability: Capability,
    pub resale_aud: f64,
    pub resale_complete_aud: f64,
    pub resale_part_out_aud: f64,
    pub depreciation_per_yr: f64,
    pub maintenance_aud: f64,
    pub tco_aud: f64,                        // C_net accross horizon
    pub payoff_vps_months: Option<f64>,      // months to repay tco vs monthly VPS line
    pub payoff_vs_existing_aud: Option<f64>, // tco − existing_node_tco (<0 → swapping pays)
    pub payoff_upgrade_months: Option<f64>,
    pub value_score: f64, // U / (ready + tco) per dollar
    pub upgrades: Vec<Upgrade>,
}

#[derive(Debug, Clone)]
pub struct Upgrade {
    pub label: String,
    pub buy_aud: f64,
    pub resale_aud: f64,
    pub add_w: f64,
    pub energy_add_aud: f64,
    pub co2_add_kg: f64,
    pub new_utility: f64,
    pub new_tco_change_aud: f64,
    pub net_payoff_aud: f64, // capability gain valued against the rent alternative
}

/// The closed-form model driver — one `run` per listing+config.
pub struct TcoModel;

impl TcoModel {
    /// Run the model for one listing+config. `fact` carries the measured CPU facts
    /// (cores/MT/year/TDP) when fetched; None → SYNTHETIC class fallbacks.
    pub fn run(
        spec: &ServerSpec,
        listing_price_aud: f64,
        delivery_aud: f64,
        missing: &[parts::MissingRisk],
        cfg: &NodeConfig,
        vps_monthly_aud: f64,
        existing_tco_aud: f64,
        fact: Option<&crate::cpu_data::CpuFact>,
    ) -> TcoResult {
        // ── 1. ready cost ─────────────────────────────────────────────
        let missing_parts_aud: f64 = missing.iter().map(|m| m.expected()).sum();
        let ready = listing_price_aud + delivery_aud + missing_parts_aud;

        // ── 2. energy / carbon over the horizon ────────────────────────
        let (idle_w, load_w) = power_budget(spec, cfg, fact);
        let en = EnergyModel::compute(idle_w, load_w, cfg.load_frac, cfg);

        // ── 3. capability (spec + measured facts) ─────────────────────
        let anchor = CapabilityAnchor::default();
        let cap = capability(spec, 24.0, 64.0, &anchor, fact);

        // ── 4. resale (complete vs part-out) ───────────────────────────
        let resale = resale_estimate(spec, listing_price_aud, cfg);

        // ── 5. TCO ─────────────────────────────────────────────────────
        let maintenance_aud = cfg.maintenance_aud_yr_hardware * cfg.horizon_years;
        let tco = ready + en.energy_cost_aud + maintenance_aud - resale.net_aud;

        // ── 6. payoff vs VPS ───────────────────────────────────────────
        let payoff_vps_months = if vps_monthly_aud > 0.0 && tco > 0.0 {
            Some(tco / vps_monthly_aud)
        } else {
            None
        };

        // ── 6b. payoff vs the existing proxmox node ─────────────────────
        // TCO delta against a node you already own: negative → this box is cheaper
        // over the horizon (incl. resale) → swapping pays.
        let payoff_vs_existing_aud = if existing_tco_aud > 0.0 {
            Some(tco - existing_tco_aud)
        } else {
            None
        };
        let payoff_upgrade_months: Option<f64> = None;

        // value = capability per net dollar
        let value_score = cap.utility / (1.0 + tco.max(1.0));

        // ── 7. upgrade deltas ──────────────────────────────────────────
        let mut upgrades = Vec::new();
        upgrade_candidates(spec, cfg, cap.utility, &mut upgrades);

        TcoResult {
            ready_cost_aud: ready,
            missing_parts_aud: missing_parts_aud,
            energy_kwh: en.energy_kwh,
            energy_cost_aud: en.energy_cost_aud,
            co2_kg: en.co2_kg,
            capability: cap,
            resale_aud: resale.net_aud,
            resale_complete_aud: resale.complete_aud,
            resale_part_out_aud: resale.part_out_aud,
            depreciation_per_yr: cfg.depreciation_rate,
            maintenance_aud,
            tco_aud: tco,
            payoff_vps_months: payoff_vps_months,
            payoff_vs_existing_aud,
            payoff_upgrade_months: None,
            value_score,
            upgrades,
        }
    }
}

/// One specific upgrade delta (commodity values SYNTHETIC).
pub fn upgrade_delta(
    label: &str,
    part: &Part,
    cfg: &NodeConfig,
    base_utility: f64,
    new_utility: f64,
) -> Upgrade {
    let en = EnergyModel::compute(part.add_w, part.add_w * 1.5, cfg.load_frac, cfg);
    let delta_tco = part.buy_aud + en.energy_cost_aud - part.resale_aud;
    Upgrade {
        label: label.to_string(),
        buy_aud: part.buy_aud,
        resale_aud: part.resale_aud,
        add_w: part.add_w,
        energy_add_aud: en.energy_cost_aud,
        co2_add_kg: en.co2_kg,
        new_utility,
        new_tco_change_aud: delta_tco,
        net_payoff_aud: (new_utility - base_utility) * 4800.0 - delta_tco, // 4800 ▸ value of 1.0 utility / lifecycle ≈ rent baseline; SYNTHETIC
    }
}

fn upgrade_candidates(
    spec: &ServerSpec,
    cfg: &NodeConfig,
    base_utility: f64,
    out: &mut Vec<Upgrade>,
) {
    // RAM lift to 128/192 if the listing lacks it
    let target_ram = if spec.ram_gb < 96 { 96 } else { 0 };
    if target_ram > 0 {
        let add = (target_ram - spec.ram_gb) as f64;
        let p = parts::ram_price_aud(add);
        let util = UtilityLiftCalc::ram(spec.ram_gb as f64 + add);
        out.push(upgrade_delta(
            &format!("+{add:.0}GB RAM → {target_ram}GB"),
            &p,
            cfg,
            base_utility,
            util,
        ));
    }
    // storage tier comparison — consumer SSD vs enterprise/M.2-RAID (the risk question)
    // present as the two storage builds
}

/// Typical per-socket core count by class (used when the title doesn't state cores).
/// SYNTHETIC — mid-bin silicon, not a per-SKU measurement.
fn typical_cores(cls: CoreClass) -> f64 {
    match cls {
        CoreClass::Platinum => 28.0,
        CoreClass::Gold => 20.0,
        CoreClass::Silver => 12.0,
        CoreClass::E5 => 12.0,
        CoreClass::E => 6.0,
        CoreClass::Unknown => 10.0,
    }
}

/// Power budget curve — per platform + parts. When a real `CpuFact` supplies the TDP,
/// the load ceiling is driven by measured TDP; otherwise SYNTHETIC class values.
pub fn power_budget(
    spec: &ServerSpec,
    _cfg: &NodeConfig,
    fact: Option<&crate::cpu_data::CpuFact>,
) -> (f64, f64) {
    let n_cpu = if spec.cpu_count > 0 {
        spec.cpu_count as f64
    } else {
        1.0
    };
    let chassis_idle = 95.0;
    let per_cpu_load = fact
        .map(|f| f.tdp_w)
        .filter(|t| *t > 0.0)
        .unwrap_or_else(|| match spec.core_efficiency_class {
            CoreClass::Platinum => 140.0,
            CoreClass::Gold => 110.0,
            CoreClass::Silver => 100.0,
            CoreClass::E5 => 95.0,
            CoreClass::E => 50.0,
            CoreClass::Unknown => 90.0,
        });
    let load_extra = per_cpu_load * n_cpu * 1.6;
    (
        chassis_idle + 60.0 * n_cpu,
        chassis_idle + load_extra + 40.0,
    )
}

/// Resale: complete-server comps (age-depreciated fraction of new-ish value) vs
/// part-out (sum of individual part resale). Seed: `min(complete, Σ parts − costs)`.
pub fn resale_estimate(spec: &ServerSpec, listing_aud: f64, cfg: &NodeConfig) -> Resale {
    // complete: a rough "platform comp" base × (1−d)^AGE, floored
    let base_platform = 1400.0; // SYNTHETIC new-ish R740xd-class AU comp
    let age = (2026.0 - spec.release_year as f64).max(0.0);
    let dep = (1.0 - cfg.depreciation_rate).powf(age);
    let complete_aud = (base_platform * dep).max(cfg.salvage_floor_aud);

    // part-out: CPU pair + RAM + drives(caddies) + misc, each by parts table
    let mut parts_list = Vec::new();
    let cpu = parts::cpu_pair(spec.core_efficiency_class);
    parts_list.push(format!("CPU pair ≈ ${:.0} resale", cpu.resale_aud));
    let ram = if spec.ram_gb > 0 {
        let p = parts::ram_price_aud(spec.ram_gb as f64);
        Some(p.resale_aud)
    } else {
        None
    };
    if let Some(r) = ram {
        parts_list.push(format!("RAM resale ≈ ${r:.0}"));
    }
    if spec.has_gpu {
        if let Some(g) = spec.gpu_field.as_ref().and_then(|f| parts::gpu(&f.value)) {
            parts_list.push(format!("GPU resale ≈ ${:.0}", g.resale_aud));
        }
    }
    if spec.drive_count_hint > 0 {
        let trays = parts::tray(spec.drive_count_hint);
        parts_list.push(format!("trays ≈ ${:.0}", trays.resale_aud));
    }
    let cpu_r = cpu.resale_aud;
    let ram_r = ram.unwrap_or(0.0);
    let gpu_r = spec
        .gpu_field
        .as_ref()
        .and_then(|f| parts::gpu(&f.value))
        .map(|g| g.resale_aud)
        .unwrap_or(0.0);
    let tray_r = parts::tray(spec.drive_count_hint).resale_aud;
    let part_sum = cpu_r + ram_r + gpu_r + tray_r;
    let part_out_aud = part_sum * 0.75; // − disassembly/fees/shipping ≈ 25%
    let net_aud = complete_aud.min(part_out_aud).max(0.0);

    let _ = listing_aud;
    Resale {
        complete_aud,
        part_out_aud,
        net_aud,
        uses_parts: parts_list,
        tainted: true,
    }
}

/// Utility after a RAM lift — the `1−e^{−R/R0}` curve with the new total.
pub struct UtilityLiftCalc;
impl UtilityLiftCalc {
    pub fn ram(new_ram: f64) -> f64 {
        (1.0 - (-new_ram / 192.0).exp()).clamp(0.0, 1.0)
    }
}

/// Compare two nodes' models side by side (any-to-any).
#[derive(Debug, Clone)]
pub struct Compare {
    pub a: TcoResult,
    pub b: TcoResult,
    pub a_name: String,
    pub b_name: String,
    pub cheaper_tco: &'static str,
    pub better_value: &'static str,
}
impl Compare {
    pub fn new(a: TcoResult, b: TcoResult, a_name: String, b_name: String) -> Self {
        let cheaper_tco = if a.tco_aud <= b.tco_aud { "A" } else { "B" };
        let better_value = if a.value_score >= b.value_score {
            "A"
        } else {
            "B"
        };
        Self {
            a,
            b,
            a_name,
            b_name,
            cheaper_tco,
            better_value,
        }
    }
}

impl ServerSpec {
    /// storage cardinality for the capability z-axis — drive count as a bay-proxy.
    pub fn storage_tb_for_score(&self) -> u32 {
        self.drive_count_hint
    }
}
