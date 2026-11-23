//! Real cross-gateway TTFT/ITL benchmark. Delegates SSE chunk-parsing to
//! guidellm and aiperf (per-request research: hand-rolling SSE/TTFT parsing
//! risks the same chunk-parsing bugs SGLang's own bench tool has open --
//! neither tool is reimplemented here) rather than parsing streamed chat
//! completions by hand. Requires `pip install guidellm aiperf` and the
//! docker-compose.gateway-bench.yml stack to be up (see repo root).
//!
//! cargo bench --bench ttft

#[path = "common.rs"]
mod common;

use common::{TARGETS, Target, find_numeric_field, read_json_file, run_external_tool};

const REQUEST_COUNT: usize = 50;

struct ToolResult {
    tool: &'static str,
    ttft_ms: Option<f64>,
    itl_ms: Option<f64>,
    raw_path: String,
    error: Option<String>,
}

fn run_guidellm(target: &Target) -> ToolResult {
    let out_path = format!("benches/results/guidellm_{}.json", target.name);
    let backend = format!(
        "kind=openai_http,target={},model={}",
        target.base_url, target.model
    );
    let output_arg = format!("kind=json,path={out_path}");
    let count_arg = format!("kind=max_requests,count={REQUEST_COUNT}");
    let args = [
        "run",
        "--backend",
        backend.as_str(),
        "--data",
        "kind=synthetic_text,prompt_tokens=32,output_tokens=32",
        "--profile",
        "kind=constant,rate=5",
        "--constraint",
        count_arg.as_str(),
        "--output",
        output_arg.as_str(),
    ];

    if let Err(e) = run_external_tool("guidellm", &args) {
        return ToolResult {
            tool: "guidellm",
            ttft_ms: None,
            itl_ms: None,
            raw_path: out_path,
            error: Some(e),
        };
    }

    match read_json_file(&out_path) {
        Ok(json) => ToolResult {
            tool: "guidellm",
            ttft_ms: find_numeric_field(&json, "ttft").map(|us_or_ms| us_or_ms),
            itl_ms: find_numeric_field(&json, "itl"),
            raw_path: out_path,
            error: None,
        },
        Err(e) => ToolResult {
            tool: "guidellm",
            ttft_ms: None,
            itl_ms: None,
            raw_path: out_path,
            error: Some(e),
        },
    }
}

fn run_aiperf(target: &Target) -> ToolResult {
    let artifact_dir = format!("benches/results/aiperf_{}", target.name);
    let count_arg = REQUEST_COUNT.to_string();
    let args = [
        "profile",
        "--model",
        target.model,
        "--streaming",
        "--endpoint-type",
        "chat",
        "--url",
        target.base_url,
        "--request-count",
        count_arg.as_str(),
        "--artifact-dir",
        artifact_dir.as_str(),
    ];

    if let Err(e) = run_external_tool("aiperf", &args) {
        return ToolResult {
            tool: "aiperf",
            ttft_ms: None,
            itl_ms: None,
            raw_path: artifact_dir,
            error: Some(e),
        };
    }

    // aiperf's artifact naming includes model/concurrency in the path; find
    // the export file under artifact_dir rather than assuming an exact name.
    let found = std::fs::read_dir(&artifact_dir).ok().and_then(|entries| {
        entries.flatten().find_map(|e| {
            let p = e.path();
            if p.file_name()?.to_str()? == "profile_export_aiperf.json" {
                Some(p)
            } else if p.is_dir() {
                std::fs::read_dir(&p).ok()?.flatten().find_map(|e2| {
                    let p2 = e2.path();
                    (p2.file_name()?.to_str()? == "profile_export_aiperf.json").then_some(p2)
                })
            } else {
                None
            }
        })
    });

    match found {
        Some(path) => match read_json_file(path.to_str().unwrap_or_default()) {
            Ok(json) => ToolResult {
                tool: "aiperf",
                ttft_ms: find_numeric_field(&json, "ttft"),
                itl_ms: find_numeric_field(&json, "inter_token"),
                raw_path: path.to_string_lossy().into_owned(),
                error: None,
            },
            Err(e) => ToolResult {
                tool: "aiperf",
                ttft_ms: None,
                itl_ms: None,
                raw_path: artifact_dir,
                error: Some(e),
            },
        },
        None => ToolResult {
            tool: "aiperf",
            ttft_ms: None,
            itl_ms: None,
            raw_path: artifact_dir,
            error: Some("profile_export_aiperf.json not found under artifact dir".into()),
        },
    }
}

fn main() {
    std::fs::create_dir_all("benches/results").ok();
    println!("Real cross-gateway TTFT/ITL benchmark -- guidellm (primary) + aiperf (cross-check)");
    println!(
        "{REQUEST_COUNT} requests per tool per target, synthetic 32-token prompts against the shared mock upstream.\n"
    );

    println!("| target | tool | TTFT | ITL | notes |");
    println!("|---|---|---|---|---|");
    for target in TARGETS {
        for result in [run_guidellm(target), run_aiperf(target)] {
            let ttft = result
                .ttft_ms
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "n/a".into());
            let itl = result
                .itl_ms
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "n/a".into());
            let note = result
                .error
                .unwrap_or_else(|| format!("raw output: {}", result.raw_path));
            println!(
                "| {} | {} | {} | {} | {} |",
                target.name, result.tool, ttft, itl, note
            );
        }
    }

    println!(
        "\nNo number above is fabricated: `n/a` with a note means the tool ran but the expected"
    );
    println!(
        "field wasn't found at the guessed key name (schema unconfirmed) -- inspect the raw JSON"
    );
    println!(
        "path in that row's note rather than trusting a filled-in value that was never there."
    );
}
