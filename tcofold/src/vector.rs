//! vector — what it costs to serve an exact scan over a dense-embedding column, in this crate's rent-vs-own terms.
//!
//! A scan service is a [`ServiceFootprint`] like any other service in `rent`: it needs vCores (set by the query rate
//! and how long a core spends per row), RAM (the scanned column must be resident), and storage (the f32 master when a
//! smaller column is scanned and the master is only read to re-rank). The per-row core time is a MEASURED input, not
//! a constant: it comes from `wirefold/bench`'s `embed` run (DRAM-resident column, unbatched and batched), read from
//! a CSV so the numbers can be replaced without touching code. Everything priced here is SYNTHETIC unless the caller
//! supplies invoices; [`Priced::tainted`] says so and downstream must label it.
//!
//!   vcores    = qps · rows · c_row / util            (c_row: core-seconds per row per query; linear in rows because
//!                                                     the scan is a fold over a static partition with an associative merge)
//!   ram_gb    = rows · bytes_per_row / 1e9
//!   storage   = rows · master_bytes_per_row / 1e9    (only when re-ranking from a master)
//!   own share = max(vcores / node_vcores, ram_gb / node_ram_gb) · (P_node(u) + capex/(12·L) + ops)
//!
//! The own cost takes the larger of the compute and memory fractions: a RAM-bound column occupies the node whatever its
//! core count, and a service bigger than a node takes several. `rent::own_monthly` shares by compute alone and clamps at
//! one node, which is wrong for a column that is all RAM and for a service that outgrows the node.

use crate::rent::{cheapest_provider, ServiceFootprint, ServiceType};
use crate::tco::{EnergyModel, NodeConfig};

/// One storage format of the column, with its measured scan cost and its measured recall.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanFormat {
    pub name: String,
    pub bytes_per_row: f64,
    /// core-seconds per row per query, column DRAM-resident, one query per pass: median and 95% interval ends.
    pub c_row: Band3,
    /// the same with `batch` queries per pass over the column (the column crosses the memory bus once for all).
    pub c_row_batched: Option<Band3>,
    pub batch: u32,
    /// recall@10 of scan + f32 re-rank on the clustered / on the isotropic corpus (`None`: not measured).
    pub recall_clustered: Option<f64>,
    pub recall_isotropic: Option<f64>,
    /// true when the format is scanned as a coarse column and the f32 master is read to re-rank.
    pub rerank: bool,
}

/// A measurement with its interval: `lo <= mid <= hi`, all finite and non-negative.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band3 {
    pub lo: f64,
    pub mid: f64,
    pub hi: f64,
}

impl Band3 {
    pub fn new(lo: f64, mid: f64, hi: f64) -> Result<Band3, String> {
        let ok = [lo, mid, hi].iter().all(|x| x.is_finite() && *x >= 0.0) && lo <= mid && mid <= hi;
        if ok {
            Ok(Band3 { lo, mid, hi })
        } else {
            Err(format!("band needs finite, non-negative lo <= mid <= hi, got {lo} {mid} {hi}"))
        }
    }
}

/// The workload: how many rows, how fast they are queried, what the master costs to keep.
#[derive(Debug, Clone, Copy)]
pub struct VectorService {
    pub rows: f64,
    pub qps: f64,
    pub master_bytes_per_row: f64,
    /// the highest core utilisation the service is run at (headroom for bursts), in (0, 1].
    pub util: f64,
    /// price the batched scan (queries arrive together) instead of one query per pass.
    pub batched: bool,
}

/// The owned node a share is taken of.
#[derive(Debug, Clone, Copy)]
pub struct OwnNode {
    pub vcores: f64,
    pub ram_gb: f64,
    pub capex: f64,
    pub life_years: f64,
    pub ops_mo: f64,
    pub idle_w: f64,
    pub load_w: f64,
}

impl Default for OwnNode {
    /// SYNTHETIC: a 16-vCore, 256 GB refurbished node, the `rent_demo` pool node with the RAM stated.
    fn default() -> Self {
        OwnNode { vcores: 16.0, ram_gb: 256.0, capex: 900.0, life_years: 4.0, ops_mo: 40.0, idle_w: 180.0, load_w: 320.0 }
    }
}

/// A monthly price band in AUD with its provenance flag.
#[derive(Debug, Clone, Copy)]
pub struct Priced {
    pub lo: f64,
    pub mid: f64,
    pub hi: f64,
    /// every rate behind this number is a SYNTHETIC placeholder (see `rent::default_rates`); label it so.
    pub tainted: bool,
}

/// One row of the answer for a format.
#[derive(Debug, Clone)]
pub struct Costed {
    pub format: String,
    pub vcores: f64,
    pub ram_gb: f64,
    pub storage_gb: f64,
    pub cloud: (String, Priced),
    pub own: Priced,
    pub recall_clustered: Option<f64>,
    pub recall_isotropic: Option<f64>,
}

impl VectorService {
    fn check(&self) -> Result<(), String> {
        if !(self.rows > 0.0 && self.qps >= 0.0 && self.util > 0.0 && self.util <= 1.0 && self.master_bytes_per_row >= 0.0) {
            return Err("rows > 0, qps >= 0, 0 < util <= 1 and master_bytes_per_row >= 0 are required".into());
        }
        Ok(())
    }

    fn c_row(&self, f: &ScanFormat) -> Band3 {
        match (self.batched, f.c_row_batched) {
            (true, Some(b)) => b,
            _ => f.c_row,
        }
    }

    /// vCores needed at the given per-row cost.
    pub fn vcores_at(&self, c_row: f64) -> f64 {
        self.qps * self.rows * c_row / self.util
    }

    /// The footprint at one point of the cost band, in `rent`'s terms.
    pub fn footprint(&self, f: &ScanFormat, c_row: f64) -> ServiceFootprint {
        ServiceFootprint {
            name: "vector-scan",
            service_type: ServiceType::Vm,
            vcores: self.vcores_at(c_row),
            ram_gb: self.rows * f.bytes_per_row / 1e9,
            storage_gb: if f.rerank { self.rows * self.master_bytes_per_row / 1e9 } else { 0.0 },
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        }
    }

    /// Monthly cost of running the service on owned nodes: the share of nodes it occupies (the larger of the compute
    /// and memory fractions, which may exceed one: a service bigger than a node takes several), each at the power its
    /// core utilisation implies, plus amortised capex and ops. Pooled, as `rent::own_monthly` is: a fractional node is a
    /// share of a node.
    pub fn own_monthly(&self, fp: &ServiceFootprint, node: &OwnNode) -> f64 {
        let cpu_nodes = fp.vcores / node.vcores;
        let nodes = cpu_nodes.max(fp.ram_gb / node.ram_gb);
        // average utilisation of the nodes the service occupies: the cores it actually uses over the cores of those
        // nodes. `fp.vcores` is sized with headroom (demand / util), so the cores in use are `util` of it.
        let u_node = if nodes > 0.0 { (self.util * cpu_nodes / nodes).clamp(0.0, 1.0) } else { 0.0 };
        let cfg = NodeConfig { horizon_years: 1.0, ..NodeConfig::default() };
        let power_mo = EnergyModel::compute(node.idle_w, node.load_w, u_node, &cfg).energy_cost_aud / 12.0;
        nodes * (power_mo + node.capex / (node.life_years * 12.0) + node.ops_mo)
    }

    /// Cost the format: the band follows the measured interval of the per-row core time.
    pub fn cost(&self, f: &ScanFormat, node: &OwnNode) -> Result<Costed, String> {
        self.check()?;
        let c = self.c_row(f);
        let at = |x: f64| {
            let fp = self.footprint(f, x);
            let cloud = cheapest_provider(&fp);
            let own = self.own_monthly(&fp, node);
            (fp, cloud, own)
        };
        let (lo, mid, hi) = (at(c.lo), at(c.mid), at(c.hi));
        let band = |a: f64, b: f64, c: f64| Priced { lo: a, mid: b, hi: c, tainted: true };
        Ok(Costed {
            format: f.name.clone(),
            vcores: mid.0.vcores,
            ram_gb: mid.0.ram_gb,
            storage_gb: mid.0.storage_gb,
            cloud: (mid.1 .0.clone(), band(lo.1 .1, mid.1 .1, hi.1 .1)),
            own: band(lo.2, mid.2, hi.2),
            recall_clustered: f.recall_clustered,
            recall_isotropic: f.recall_isotropic,
        })
    }

    /// Cost every format, keep those whose recall (the worse of the two corpora measured) meets `min_recall`, and
    /// order by the cheaper of renting and owning at the middle of the band. A format with no recall measurement
    /// is excluded rather than assumed to pass.
    pub fn rank(&self, formats: &[ScanFormat], node: &OwnNode, min_recall: f64) -> Result<Vec<Costed>, String> {
        let mut out = Vec::new();
        for f in formats {
            // `f64::min` returns the other operand when one is NaN, so a non-finite recall must be excluded
            // explicitly: it is not a measurement, and must not pass the floor on the strength of the other corpus
            let worst = match (f.recall_clustered, f.recall_isotropic) {
                (Some(a), Some(b)) if a.is_finite() && b.is_finite() => a.min(b),
                _ => continue,
            };
            if worst < min_recall {
                continue;
            }
            out.push(self.cost(f, node)?);
        }
        out.sort_by(|a, b| {
            let ca = a.cloud.1.mid.min(a.own.mid);
            let cb = b.cloud.1.mid.min(b.own.mid);
            ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(out)
    }
}

/// Parse the measured table. One header line, then rows of
/// `format,bytes_per_row,c_lo,c_mid,c_hi,cb_lo,cb_mid,cb_hi,batch,recall_clustered,recall_isotropic,rerank`
/// (the batched columns and a recall may be empty = not measured; `rerank` is 0 or 1). Lines starting `#` are skipped.
pub fn parse_formats(csv: &str) -> Result<Vec<ScanFormat>, String> {
    let mut out = Vec::new();
    let mut lines = csv.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#'));
    lines.next().ok_or("empty table")?;
    for (i, line) in lines.enumerate() {
        let c: Vec<&str> = line.split(',').map(str::trim).collect();
        let at = |k: usize| format!("row {}: ", i + 1) + &format!("column {k}");
        if c.len() != 12 {
            return Err(format!("row {}: expected 12 columns, found {}", i + 1, c.len()));
        }
        let num = |k: usize| c[k].parse::<f64>().map_err(|_| format!("{} is not a number: {:?}", at(k), c[k]));
        let opt = |k: usize| if c[k].is_empty() { Ok(None) } else { num(k).map(Some) };
        // a recall is a fraction: NaN or infinity parse as numbers but are not measurements
        let recall = |k: usize| match opt(k)? {
            Some(r) if !(r.is_finite() && (0.0..=1.0).contains(&r)) => Err(format!("{} must be a recall in [0, 1], got {r}", at(k))),
            other => Ok(other),
        };
        let bytes = num(1)?;
        if !(bytes > 0.0) {
            return Err(format!("{} must be positive", at(1)));
        }
        let batched = match (opt(5)?, opt(6)?, opt(7)?) {
            (Some(a), Some(b), Some(d)) => Some(Band3::new(a, b, d)?),
            (None, None, None) => None,
            _ => return Err(format!("row {}: the batched band is all three columns or none", i + 1)),
        };
        out.push(ScanFormat {
            name: c[0].to_string(),
            bytes_per_row: bytes,
            c_row: Band3::new(num(2)?, num(3)?, num(4)?)?,
            c_row_batched: batched,
            batch: c[8].parse().map_err(|_| format!("{} is not a whole number", at(8)))?,
            recall_clustered: recall(9)?,
            recall_isotropic: recall(10)?,
            rerank: match c[11] {
                "0" => false,
                "1" => true,
                x => return Err(format!("{} must be 0 or 1, got {x:?}", at(11))),
            },
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(name: &str, bytes: f64, c: f64, rerank: bool) -> ScanFormat {
        ScanFormat {
            name: name.into(),
            bytes_per_row: bytes,
            c_row: Band3::new(c * 0.9, c, c * 1.1).unwrap(),
            c_row_batched: Some(Band3::new(c * 0.2, c * 0.25, c * 0.3).unwrap()),
            batch: 16,
            recall_clustered: Some(1.0),
            recall_isotropic: Some(1.0),
            rerank,
        }
    }
    fn svc() -> VectorService {
        VectorService { rows: 10e6, qps: 10.0, master_bytes_per_row: 4096.0, util: 0.6, batched: false }
    }

    #[test]
    fn cores_are_linear_in_rows_and_in_qps_and_inverse_in_util() {
        let f = fmt("a", 1028.0, 2e-7, true);
        let base = svc().footprint(&f, 2e-7).vcores;
        let mut s = svc();
        s.rows *= 2.0;
        assert!((s.footprint(&f, 2e-7).vcores - 2.0 * base).abs() < 1e-9);
        let mut s = svc();
        s.qps *= 3.0;
        assert!((s.footprint(&f, 2e-7).vcores - 3.0 * base).abs() < 1e-9);
        let mut s = svc();
        s.util = 0.3;
        assert!((s.footprint(&f, 2e-7).vcores - 2.0 * base).abs() < 1e-9);
    }

    #[test]
    fn ram_is_the_scanned_column_and_storage_the_master_only_when_reranking() {
        let coarse = svc().footprint(&fmt("c", 260.0, 1e-8, true), 1e-8);
        assert!((coarse.ram_gb - 2.6).abs() < 1e-9 && (coarse.storage_gb - 40.96).abs() < 1e-9);
        let master = svc().footprint(&fmt("f32", 4096.0, 1e-7, false), 1e-7);
        assert!((master.ram_gb - 40.96).abs() < 1e-9 && master.storage_gb == 0.0);
    }

    #[test]
    fn batching_lowers_the_cores_by_the_measured_ratio() {
        let f = fmt("a", 1028.0, 2e-7, true);
        let one = svc().cost(&f, &OwnNode::default()).unwrap();
        let mut s = svc();
        s.batched = true;
        let many = s.cost(&f, &OwnNode::default()).unwrap();
        assert!((many.vcores / one.vcores - 0.25).abs() < 1e-9);
        assert!(many.cloud.1.mid < one.cloud.1.mid);
    }

    #[test]
    fn a_ram_bound_column_takes_a_memory_share_of_the_owned_node() {
        // almost no compute, but 128 GB of the 256 GB node: the share is one half, not ~zero
        let mut s = svc();
        s.qps = 0.001;
        let f = fmt("f32", 12_800.0, 1e-9, false);
        let c = s.cost(&f, &OwnNode::default()).unwrap();
        assert!(c.own.mid > 0.45 * (OwnNode::default().capex / 48.0 + OwnNode::default().ops_mo));
    }

    #[test]
    fn own_cost_keeps_growing_past_one_node() {
        let f = fmt("a", 1028.0, 2e-7, true);
        let node = OwnNode::default();
        let mut s = svc();
        s.qps = 50.0; // 150 vCores on a 16-vCore node
        let big = s.cost(&f, &node).unwrap().own.mid;
        s.qps = 100.0;
        let bigger = s.cost(&f, &node).unwrap().own.mid;
        assert!(big > 5.0 * (node.capex / 48.0 + node.ops_mo), "{big}");
        assert!((bigger / big - 2.0).abs() < 0.05, "doubling the rate roughly doubles the nodes: {big} -> {bigger}");
    }

    #[test]
    fn a_busy_node_draws_more_power_than_an_idle_one_and_headroom_is_not_load() {
        // both services occupy exactly one node: one by memory with almost no cores, one by cores with almost no memory
        let node = OwnNode::default();
        let mem = ServiceFootprint { name: "m", service_type: ServiceType::Vm, vcores: 0.01, ram_gb: node.ram_gb, storage_gb: 0.0, saas_aud_month: 0.0, gb_egress_month: 0.0, alt: "" };
        let cpu = ServiceFootprint { vcores: node.vcores, ram_gb: 0.01, ..mem.clone() };
        // (load_w - idle_w) kW over a month at the default tariff is about A$34.75 at full load
        let full = (node.load_w - node.idle_w) / 1000.0 * 8760.0 * 0.34 / 12.0;
        let mut s = svc();
        s.util = 1.0;
        let d1 = s.own_monthly(&cpu, &node) - s.own_monthly(&mem, &node);
        assert!((d1 - full).abs() < 1.0, "full load: {d1} vs {full}");
        // the footprint was sized with 40% headroom, so the cores in use are 60% of it: 60% of the power step
        s.util = 0.6;
        let d6 = s.own_monthly(&cpu, &node) - s.own_monthly(&mem, &node);
        assert!((d6 - 0.6 * full).abs() < 1.0, "headroom must not be priced as load: {d6} vs {}", 0.6 * full);
    }

    #[test]
    fn the_band_follows_the_measured_interval_and_is_ordered() {
        let c = svc().cost(&fmt("a", 1028.0, 2e-7, true), &OwnNode::default()).unwrap();
        assert!(c.cloud.1.lo <= c.cloud.1.mid && c.cloud.1.mid <= c.cloud.1.hi && c.cloud.1.hi > c.cloud.1.lo);
        assert!(c.own.lo <= c.own.mid && c.own.mid <= c.own.hi);
        assert!(c.cloud.1.tainted && c.own.tainted);
    }

    #[test]
    fn rank_drops_formats_under_the_recall_floor_and_those_never_measured() {
        let mut weak = fmt("weak", 68.0, 1e-9, true);
        weak.recall_isotropic = Some(0.01);
        let mut unknown = fmt("unknown", 68.0, 1e-9, true);
        unknown.recall_clustered = None;
        let ok = fmt("ok", 1028.0, 2e-7, true);
        let r = svc().rank(&[weak, unknown, ok], &OwnNode::default(), 0.95).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].format, "ok");
    }

    #[test]
    fn a_non_finite_recall_is_not_a_measurement() {
        // parse refuses it
        for bad in ["NaN", "inf", "-0.1", "1.5"] {
            let csv = format!("h\nint8,1028,1e-7,2e-7,3e-7,,,,16,1.0,{bad},1\n");
            assert!(parse_formats(&csv).is_err(), "{bad} must be refused");
        }
        // and a format built directly with a NaN recall cannot pass the floor on the other corpus's value
        let mut f = fmt("nan", 1028.0, 2e-7, true);
        f.recall_isotropic = Some(f64::NAN);
        assert!(svc().rank(&[f], &OwnNode::default(), 0.95).unwrap().is_empty());
    }

    #[test]
    fn rank_orders_by_the_cheaper_of_renting_and_owning() {
        let r = svc().rank(&[fmt("slow", 4096.0, 9e-7, false), fmt("fast", 260.0, 1e-8, true)], &OwnNode::default(), 0.0).unwrap();
        assert_eq!(r[0].format, "fast");
    }

    #[test]
    fn parse_round_trips_and_refuses_malformed_rows() {
        let good = "format,bytes,c_lo,c_mid,c_hi,cb_lo,cb_mid,cb_hi,batch,rc,ri,rerank\n# note\nint8,1028,1e-7,2e-7,3e-7,,,,16,1.0,1.0,1\n";
        let f = parse_formats(good).unwrap();
        assert_eq!(f.len(), 1);
        assert!(f[0].c_row_batched.is_none() && f[0].rerank && f[0].c_row.mid == 2e-7);
        assert!(parse_formats("h\nint8,1028,3e-7,2e-7,1e-7,,,,16,1,1,1\n").is_err()); // disordered band
        assert!(parse_formats("h\nint8,0,1e-7,2e-7,3e-7,,,,16,1,1,1\n").is_err()); // zero width
        assert!(parse_formats("h\nint8,1028,1e-7,2e-7,3e-7,1e-8,,,16,1,1,1\n").is_err()); // half a band
        assert!(parse_formats("h\nint8,1028,1e-7,2e-7,3e-7,,,,16,1,1,2\n").is_err()); // bad flag
        assert!(parse_formats("h\nint8,1028\n").is_err());
    }

    #[test]
    fn invalid_services_are_refused() {
        let mut s = svc();
        s.util = 0.0;
        assert!(s.cost(&fmt("a", 1.0, 1e-7, false), &OwnNode::default()).is_err());
        let mut s = svc();
        s.rows = 0.0;
        assert!(s.cost(&fmt("a", 1.0, 1e-7, false), &OwnNode::default()).is_err());
    }
}
