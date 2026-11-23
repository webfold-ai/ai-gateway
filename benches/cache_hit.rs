//! Real cross-gateway cache-behavior probe. Sends the identical prompt N
//! times per target and reports the raw latency distribution -- deliberately
//! does NOT force a single "hit rate %" definition across tools with
//! different caching strategies (exact-match, semantic, none at all); some
//! targets may show no latency drop at all if their cache is disabled by
//! default, and that's a real result, not a bug in this harness.
//!
//! cargo bench --bench cache_hit

#[path = "common.rs"]
mod common;

use common::{ProbeResult, TARGETS, calculate_percentiles, probe_chat_completion};
use std::time::Duration;

const REPEATS: usize = 30;
const PROMPT: &str = "How does the affine loop collapse fixed point work?";
const TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    println!(
        "Real cross-gateway cache-behavior probe -- {REPEATS} identical requests per target.\n"
    );
    println!("| target | first_call_us | repeat_p50_us | repeat_p99_us | errors | notes |");
    println!("|---|---|---|---|---|---|");

    for target in TARGETS {
        let first = probe_chat_completion(target, PROMPT, TIMEOUT);
        let (first_us, mut unreachable_reason) = match &first {
            ProbeResult::Ok { elapsed_us, .. } => (Some(*elapsed_us), None),
            ProbeResult::Unreachable(reason) => (None, Some(reason.clone())),
        };

        if first_us.is_none() {
            println!(
                "| {} | n/a | n/a | n/a | n/a | UNREACHABLE: {} |",
                target.name,
                unreachable_reason.take().unwrap_or_default()
            );
            continue;
        }

        let mut repeat_latencies = Vec::with_capacity(REPEATS);
        let mut errors = 0usize;
        for _ in 0..REPEATS {
            match probe_chat_completion(target, PROMPT, TIMEOUT) {
                ProbeResult::Ok { elapsed_us, status } => {
                    if status >= 400 {
                        errors += 1;
                    }
                    repeat_latencies.push(elapsed_us);
                }
                ProbeResult::Unreachable(_) => errors += 1,
            }
        }

        let pct = calculate_percentiles(repeat_latencies);
        let drop_note = if pct.p50_us < first_us.unwrap() * 0.5 {
            "repeat calls notably faster than first -- likely cache hit".to_string()
        } else {
            "no clear latency drop on repeat -- cache may be disabled/absent for this target"
                .to_string()
        };

        println!(
            "| {} | {:.1} | {:.1} | {:.1} | {} | {} |",
            target.name,
            first_us.unwrap(),
            pct.p50_us,
            pct.p99_us,
            errors,
            drop_note
        );
    }

    println!(
        "\nInterpretation is left to the note column deliberately: a real cache hit and a fast"
    );
    println!("uncached mock-upstream response can look similar in raw latency alone. Cross-check");
    println!("against each gateway's own cache-hit metrics/headers before quoting a hit rate.");
}
