//! Build-time release gate. Runtime authorization is strict at every version.
use std::collections::BTreeSet;

pub const INVENTORY: &str = include_str!("tenant-callers.tsv");

// Removing a row cannot silently clear an outstanding migration.
const REQUIRED: &[&str] = &[
    "saas-chat",
    "saas-repository",
    "saas-judge",
    "saas-models",
    "saas-llm-slot",
    "saas-answers",
    "pi-provider",
    "biota-chat",
    "biota-completions",
    "biota-embeddings",
    "biota-models",
    "langwatch-provider",
    "langevals-bridge",
    "langevals-deepeval",
    "langevals-promptfoo",
    "langevals-ndjson",
    "langevals-harbor",
    "saas-answer-eval",
    "caretaker-review",
    "metrics-scrapers",
    "telos-static-chat",
    "telos-static-usage",
];

fn version(s: &str) -> Option<[u32; 3]> {
    let mut fields = s.split('.');
    let mut result = [0; 3];
    for n in &mut result {
        let field = fields.next()?;
        if !field.bytes().all(|b| b.is_ascii_digit()) || (field.len() > 1 && field.starts_with('0'))
        {
            return None;
        }
        *n = field.parse().ok()?;
    }
    fields.next().is_none().then_some(result)
}

pub fn check(gateway: &str, inventory: &str) -> Result<(), String> {
    // Cargo validates the package version. Include release candidates in the cutoff.
    let core = gateway.split(['-', '+']).next().unwrap_or_default();
    let cutoff = version(core).ok_or("invalid gateway version")? >= [0, 12, 0];
    let mut seen = BTreeSet::new();
    for row in inventory.lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<_> = row.split('\t').collect();
        let &[id, route, minimum, header, source, deployed, receipt] = fields.as_slice() else {
            return Err("malformed tenant inventory".into());
        };
        if !REQUIRED.contains(&id)
            || !seen.insert(id)
            || !matches!(
                (id, route),
                ("metrics-scrapers", "/metrics")
                    | ("telos-static-chat", "/v1/chat/completions")
                    | ("telos-static-usage", "/v1/usage")
                    | ("langevals-harbor", "child-configured")
                    | ("biota-completions", "completions")
                    | ("biota-embeddings", "embeddings")
                    | ("saas-models" | "saas-llm-slot" | "biota-models", "models")
                    | (
                        "saas-chat"
                            | "saas-repository"
                            | "saas-judge"
                            | "saas-answers"
                            | "pi-provider"
                            | "biota-chat"
                            | "langwatch-provider"
                            | "langevals-bridge"
                            | "langevals-deepeval"
                            | "langevals-promptfoo"
                            | "langevals-ndjson"
                            | "saas-answer-eval"
                            | "caretaker-review",
                        "chat/completions"
                    )
            )
            || header != "x-webfold-tenant"
            || !source.contains('/')
            || !source.contains('#')
        {
            return Err(format!("invalid tenant inventory entry: {id}"));
        }
        let minimum = version(minimum).ok_or_else(|| format!("bad minimum for {id}"))?;
        if !cutoff && matches!(deployed, "pending" | "stale") && receipt == "pending" {
            continue;
        }
        let deployed =
            version(deployed).ok_or_else(|| format!("unverified tenant caller: {id}"))?;
        if (cutoff && deployed < minimum)
            || receipt.len() != 64
            || !receipt.bytes().all(|b| b.is_ascii_hexdigit())
            || receipt.bytes().all(|b| b == b'0')
        {
            return Err(format!("stale or unverified tenant caller: {id}"));
        }
    }
    for id in REQUIRED {
        if !seen.contains(id) {
            return Err(format!("missing tenant caller: {id}"));
        }
    }
    Ok(())
}
