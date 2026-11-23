//! Real cross-gateway fault-injection probe. The shared mock upstream
//! injects HTTP 503 on MOCK_FAULT_RATE of its own requests (set via
//! docker-compose.gateway-bench.yml); this measures how much of that failure
//! rate each gateway actually surfaces to the caller vs. absorbs via its own
//! retry/fallback/circuit-breaker logic. A gateway with no fallback
//! configured will legitimately show ~the same error rate as the injected
//! fault rate -- that's a real result about this specific config, not a
//! benchmark bug.
//!
//! cargo bench --bench fault_injection

#[path = "common.rs"]
mod common;

use common::{ProbeResult, TARGETS, probe_chat_completion};
use std::time::Duration;

const REQUEST_COUNT: usize = 100;
const PROMPT: &str = "Resilience chaos test request";
const TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    println!("Real cross-gateway fault-injection probe -- {REQUEST_COUNT} requests per target");
    println!(
        "against the mock upstream's injected fault rate (see MOCK_FAULT_RATE in docker-compose.gateway-bench.yml).\n"
    );
    println!(
        "| target | requests | succeeded | client_errors_4xx | server_errors_5xx | unreachable |"
    );
    println!("|---|---|---|---|---|---|");

    for target in TARGETS {
        let mut succeeded = 0usize;
        let mut errors_4xx = 0usize;
        let mut errors_5xx = 0usize;
        let mut unreachable = 0usize;

        for i in 0..REQUEST_COUNT {
            match probe_chat_completion(target, &format!("{PROMPT} {i}"), TIMEOUT) {
                ProbeResult::Ok { status, .. } => match status {
                    200..=299 => succeeded += 1,
                    400..=499 => errors_4xx += 1,
                    500..=599 => errors_5xx += 1,
                    _ => {}
                },
                ProbeResult::Unreachable(_) => unreachable += 1,
            }
        }

        println!(
            "| {} | {REQUEST_COUNT} | {} | {} | {} | {} |",
            target.name, succeeded, errors_4xx, errors_5xx, unreachable
        );
    }

    println!("\nA target showing `unreachable` for every request is a real setup failure to fix");
    println!("(check docker-compose.gateway-bench.yml), not a fault-tolerance result to report.");
}
