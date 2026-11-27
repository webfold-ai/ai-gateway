//! Shared helpers for the gateway-bench harness (ttft/cache_hit/fault_injection).
//! Every number these benches print comes from a real HTTP call to a real
//! process on localhost -- if a target is unreachable it is reported as
//! UNREACHABLE, never silently skipped or filled with a guess.

// Each bench binary (`ttft`, `cache_hit`, `fault_injection`) includes this module via
// `#[path = "common.rs"] mod common;` and uses a distinct subset of its helpers.
#![allow(dead_code)]

use std::io::Read;
use std::process::Command;
use std::time::{Duration, Instant};

pub struct Target {
    pub name: &'static str,
    pub base_url: &'static str,
    pub model: &'static str,
}

/// All targets share the same mock upstream (benches/fixtures/mock_upstream.py)
/// via docker-compose.gateway-bench.yml -- gateway overhead is what's being
/// measured, not real-provider network variance.
pub const TARGETS: &[Target] = &[
    Target {
        name: "ai-gateway",
        base_url: "http://localhost:3100/v1",
        model: "mock-model",
    },
    Target {
        name: "litellm",
        base_url: "http://localhost:4000/v1",
        model: "mock-model",
    },
    Target {
        name: "bifrost",
        base_url: "http://localhost:8080/v1",
        model: "mock-model",
    },
    Target {
        name: "portkey",
        base_url: "http://localhost:8787/v1",
        model: "mock-model",
    },
];

pub struct Percentiles {
    pub mean_us: f64,
    pub p50_us: f64,
    pub p90_us: f64,
    pub p99_us: f64,
    pub p99_9_us: f64,
}

pub fn calculate_percentiles(mut samples_us: Vec<f64>) -> Percentiles {
    samples_us.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = samples_us.len();
    if n == 0 {
        return Percentiles {
            mean_us: 0.0,
            p50_us: 0.0,
            p90_us: 0.0,
            p99_us: 0.0,
            p99_9_us: 0.0,
        };
    }
    let pct = |p: f64| -> f64 {
        let idx = ((p / 100.0) * (n as f64 - 1.0)).round() as usize;
        samples_us[idx.min(n - 1)]
    };
    let mean = samples_us.iter().sum::<f64>() / n as f64;
    Percentiles {
        mean_us: mean,
        p50_us: pct(50.0),
        p90_us: pct(90.0),
        p99_us: pct(99.0),
        p99_9_us: pct(99.9),
    }
}

pub enum ProbeResult {
    Ok { elapsed_us: f64, status: u16 },
    Unreachable(String),
}

/// Minimal blocking chat-completions POST -- used by cache_hit.rs and
/// fault_injection.rs, which only need wall-clock latency + status code, not
/// SSE chunk parsing (that's what ttft.rs delegates to guidellm/aiperf for).
pub fn probe_chat_completion(target: &Target, prompt: &str, timeout: Duration) -> ProbeResult {
    let client = match reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
    {
        Ok(c) => c,
        Err(e) => return ProbeResult::Unreachable(format!("client build failed: {e}")),
    };
    let body = serde_json::json!({
        "model": target.model,
        "messages": [{"role": "user", "content": prompt}],
        "stream": false,
    });
    let start = Instant::now();
    match client
        .post(format!("{}/chat/completions", target.base_url))
        .json(&body)
        .send()
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let _ = resp.bytes(); // drain so the connection can be reused/measured fairly
            ProbeResult::Ok {
                elapsed_us: start.elapsed().as_nanos() as f64 / 1000.0,
                status,
            }
        }
        Err(e) => ProbeResult::Unreachable(e.to_string()),
    }
}

/// Runs an external CLI tool (guidellm / aiperf) and returns its stdout, or
/// an explicit reason it didn't run -- never fabricates output on failure.
pub fn run_external_tool(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program).args(args).output().map_err(|e| {
        format!("{program} not runnable: {e} (is it installed? `pip install {program}`)")
    })?;
    if !output.status.success() {
        return Err(format!(
            "{program} exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Recursively searches a JSON value for the first numeric field whose key
/// (case-insensitive) contains `needle`. Used because guidellm's and
/// aiperf's exact output schema isn't confirmed at the field level -- this
/// finds the real number if it's there, and returns None (never a guess) if
/// it isn't, so callers can disclose "not found" instead of fabricating.
pub fn find_numeric_field(value: &serde_json::Value, needle: &str) -> Option<f64> {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if k.to_lowercase().contains(needle)
                    && let Some(n) = v.as_f64()
                {
                    return Some(n);
                }
            }
            for (_, v) in map {
                if let Some(n) = find_numeric_field(v, needle) {
                    return Some(n);
                }
            }
            None
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                if let Some(n) = find_numeric_field(v, needle) {
                    return Some(n);
                }
            }
            None
        }
        _ => None,
    }
}

pub fn read_json_file(path: &str) -> Result<serde_json::Value, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mut s = String::new();
    f.read_to_string(&mut s)
        .map_err(|e| format!("read {path}: {e}"))?;
    serde_json::from_str(&s).map_err(|e| format!("parse {path}: {e}"))
}
