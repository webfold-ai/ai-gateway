//! fleet — the actual hardware we own (inventoried 2026-08-30, see tcofold/data/fleet.md).
//!
//! The buy/don't-buy index in `needs.rs` answers "would we buy THIS listing?"; this face answers
//! "is THIS better than what we already run?" — comparing a candidate listing against the real
//! fleet nodes, not against a fictional R730xd baseline.
//!
//! Data source: SSH `lscpu`/`free`/`lspci`/`lsblk` on each Proxmox node, documented in
//! `tcofold/data/fleet.md`. The `DEFAULT_FLEET` below mirrors that document.

use crate::spec::ServerSpec;

/// One real fleet node.
#[derive(Debug, Clone)]
pub struct FleetNode {
    pub name: &'static str,
    pub ip: &'static str,
    pub chassis: &'static str, // "converted-atx" | "mini-pc"
    pub cpu_model: &'static str,
    pub cores: u32, // physical
    pub threads: u32,
    pub ram_gb: f64,
    /// headline high-speed NIC the node carries (10G/25G/100G or 2.5G)
    pub nic: &'static str,
    /// whether this node carries a 10GbE-or-faster, SFP+/QSFP class NIC
    pub has_10gbe: bool,
    /// approx idle+load watts (SYNTHETIC — not measured at the wall; see fleet.md)
    pub idle_w: f64,
    pub load_w: f64,
}

/// The fleet as of the 2026-08-30 inventory (mirrors tcofold/data/fleet.md).
pub const DEFAULT_FLEET: &[FleetNode] = &[
    FleetNode {
        name: "twnhost1",
        ip: "10.0.101.2",
        chassis: "converted-atx",
        cpu_model: "AMD Ryzen 7 5700X",
        cores: 8,
        threads: 16,
        ram_gb: 125.0,
        nic: "Mellanox ConnectX-5 ×2 (100G-class)",
        has_10gbe: true,
        idle_w: 90.0,
        load_w: 170.0,
    },
    FleetNode {
        name: "twnhost2",
        ip: "10.0.101.3",
        chassis: "converted-atx",
        cpu_model: "AMD Ryzen 5 8600G",
        cores: 6,
        threads: 12,
        ram_gb: 60.0,
        nic: "Intel 82599ES ×2 (10G SFP+)",
        has_10gbe: true,
        idle_w: 60.0,
        load_w: 130.0,
    },
    FleetNode {
        name: "twnhost3",
        ip: "10.0.101.4",
        chassis: "converted-atx",
        cpu_model: "Intel i7-12700KF",
        cores: 12,
        threads: 20,
        ram_gb: 31.0,
        nic: "Intel 82599ES ×2 (10G SFP+)",
        has_10gbe: true,
        idle_w: 70.0,
        load_w: 150.0,
    },
    FleetNode {
        name: "mini1",
        ip: "10.0.103.2",
        chassis: "mini-pc",
        cpu_model: "Intel i5-12600H",
        cores: 12,
        threads: 16,
        ram_gb: 31.0,
        nic: "Intel I226-V ×2 (2.5G)",
        has_10gbe: false,
        idle_w: 15.0,
        load_w: 60.0,
    },
    FleetNode {
        name: "mini2",
        ip: "10.0.103.3",
        chassis: "mini-pc",
        cpu_model: "AMD Ryzen 7 7840HS",
        cores: 8,
        threads: 16,
        ram_gb: 28.0,
        nic: "Realtek RTL8125 ×2 (2.5G)",
        has_10gbe: false,
        idle_w: 15.0,
        load_w: 65.0,
    },
];

/// Fleet summary row for reporting.
impl FleetNode {
    pub fn summary(&self) -> String {
        format!(
            "{} {} {} ({}c/{}t) {}GB {} {}W→{}W",
            self.name,
            self.ip,
            self.chassis,
            self.cores,
            self.threads,
            self.ram_gb as i64,
            self.nic,
            self.idle_w,
            self.load_w,
        )
    }
}

/// How strongly one candidate listing matches the fleet's actual hardware pattern.
/// Ranges 0..1; higher = a natural upgrade/enough node. Drives "is this better than what we
/// run", used alongside the needs verdict.
#[derive(Debug, Clone, Default)]
pub struct FleetFit {
    /// (candidate threads / median fleet threads), clamped
    pub cpu_ratio: f64,
    /// candidate RAM vs the fleet node it would extend (target = highest fleet RAM ≤ budget)
    pub ram_ratio: f64,
    /// 1.0 if the candidate adds ≥10GbE where a fleet node lacks it; else 0
    pub nic_adds_10gbe: f64,
    /// 1.0 if mini-pc form factor (matches the 2 mini nodes), 0.5 ATX
    pub form_factor: f64,
    pub score: f64,
}

/// Evaluate a candidate against the fleet. `highest_ram_gb` = the fleet RAM ceiling for this
/// slot (defaults to the worst node when unknown). Higher score = better fleet fit.
pub fn fleet_fit(
    candidate_cores: u32,
    candidate_ram_gb: f64,
    has_10gbe: bool,
    is_mini: bool,
    fleet: &[FleetNode],
) -> FleetFit {
    // median fleet threads (and ram) as the yardstick
    let mut fs = fleet.to_vec();
    fs.sort_by(|a, b| a.threads.cmp(&b.threads));
    let med_threads = fs[fs.len() / 2].threads as f64;

    let cpu_ratio = (candidate_cores as f64 / med_threads).clamp(0.0, 1.5);
    // RAM: how far above the *lowest* fleet node's offset is this
    let bot_ram = fleet.iter().map(|n| n.ram_gb).fold(f64::INFINITY, f64::min);
    let ram_ratio = ((candidate_ram_gb - bot_ram) / bot_ram.max(1.0) * 0.5 + 0.5).clamp(0.0, 1.2);
    let nic_adds_10gbe = if has_10gbe { 1.0 } else { 0.25 };
    let form_factor = if is_mini { 1.0 } else { 0.6 };

    let score = (25.0 * cpu_ratio.clamp(0.0, 1.0)
        + 30.0 * ram_ratio.clamp(0.0, 1.0)
        + 30.0 * nic_adds_10gbe
        + 15.0 * form_factor)
        / 100.0;

    FleetFit {
        cpu_ratio,
        ram_ratio,
        nic_adds_10gbe,
        form_factor,
        score,
    }
}

impl FleetFit {
    pub fn verdict(&self) -> &'static str {
        if self.score >= 0.65 {
            "better than what we run — strong candidate"
        } else if self.score >= 0.45 {
            "comparable — consider if cheaper than current node"
        } else {
            "not an upgrade over the fleet"
        }
    }
}

/// Convenience: a `ServerSpec`-to-fleet fit (uses the spec's cores/RAM, 10G inferred from a
/// title token). Returns the best-scoring node the listing would beat.
pub fn fit_spec<'a>(
    spec: &ServerSpec,
    title: &str,
    fleet: &'a [FleetNode],
) -> (FleetFit, Option<&'a FleetNode>) {
    let cores = spec
        .cpu_cores_hint
        .as_ref()
        .and_then(|c| c.value.parse::<u32>().ok())
        .unwrap_or(spec.cpu_count.saturating_mul(8));
    let ram = spec.ram_gb as f64;
    let t = title.to_lowercase();
    let has_10g = t.contains("10g")
        || t.contains("sfp+")
        || t.contains("connectx")
        || t.contains("82599")
        || t.contains("x710");
    let is_mini =
        t.contains("mini") || t.contains("nuc") || t.contains("ms-0") || t.contains("sff");

    // best node shape = the node with similar RAM so an upgrade is meaningful
    let node = fleet
        .iter()
        .max_by_key(|n| (n.has_10gbe as u8, (n.ram_gb - ram).abs() as i64));
    let fit = fleet_fit(cores, ram, has_10g, is_mini, fleet);
    (fit, node)
}
