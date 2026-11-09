//! vector_demo — the cost of serving an exact embedding scan, per storage format, rent-vs-own.
//!
//!   cargo run -q -p tcofold --example vector_demo [path/to/embed-scan.csv]
//!
//! Reads the table wirefold/bench's `embed` run measured (core-seconds per row per query with its 95% interval, DRAM-
//! resident column, unbatched and 16 queries per pass; recall@10 after an f32 re-rank on a clustered and an isotropic
//! synthetic corpus), prices every format measured on both corpora (marking those whose recall falls under 0.95 on either), and prints the cheaper of renting (cheapest of
//! the five providers) and owning (the node share), with the band the measurement interval gives.
//!
//! The measurements are on SYNTHETIC vectors on one 4-core machine; the rates are SYNTHETIC. Nothing here is calibrated.

use tcofold::vector::{parse_formats, OwnNode, VectorService};

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/data/embed-scan.csv").to_string());
    let csv = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
    let formats = parse_formats(&csv).unwrap_or_else(|e| panic!("{path}: {e}"));
    let node = OwnNode::default();
    println!("═══ embedding scan: rent-vs-own per storage format (A$/month, SYNTHETIC rates, uncalibrated) ═══");
    println!("measured table: {path} ({} formats)\n", formats.len());
    for rows in [10e6, 100e6] {
        for qps in [1.0, 50.0] {
            for batched in [false, true] {
                let svc = VectorService { rows, qps, master_bytes_per_row: 4096.0, util: 0.6, batched };
                println!("── {:.0}M rows, {qps} QPS, {} ──", rows / 1e6, if batched { "16 queries per pass" } else { "one query per pass" });
                println!("  {:<14} {:>7} {:>9} {:>11}  {:>26}  {:>26}  {:>9}", "format", "vCores", "RAM GB", "recall c/i", "rent (best provider) band", "own-node share band", "cheaper");
                match svc.rank(&formats, &node, 0.0) {
                    Err(e) => println!("  {e}"),
                    Ok(r) => {
                        for c in r {
                            let (rc, ri) = (c.recall_clustered.unwrap_or(0.0), c.recall_isotropic.unwrap_or(0.0));
                            let rec = format!("{rc:.2}/{ri:.2}{}", if rc.min(ri) < 0.95 { "*" } else { " " });
                            let (rl, ro) = (&c.cloud.1, &c.own);
                            println!(
                                "  {:<14} {:>7.1} {:>9.1} {:>11}  {:>9.0} [{:>5.0}-{:>6.0}] {:<3}  {:>9.0} [{:>5.0}-{:>6.0}]  {:>9}",
                                c.format, c.vcores, c.ram_gb, rec, rl.mid, rl.lo, rl.hi, &c.cloud.0[..c.cloud.0.len().min(3)],
                                ro.mid, ro.lo, ro.hi,
                                if ro.mid < rl.mid { "own" } else { "rent" }
                            );
                        }
                    }
                }
                println!();
            }
        }
    }
    println!("recall c/i = recall@10 after the f32 re-rank on the clustered / isotropic synthetic corpus; * = under 0.95 on one of them,");
    println!("so its price is for a result a real model may not give you. Formats never measured on both corpora are left out.");
}
