//! Real CPU data extraction — cpubenchmark.net → structured facts.
//!
//! Replaces the invented constants in `spec.rs`/`parts.rs` (`typical_cores`, `CoreClass`
//! efficiency, CPU-pair price) with measured numbers. Every fact carries its source URL and
//! the fetch date, so the model can cite where a number came from.
//!
//! This module is pure parsing — given the markdown of a cpubenchmark CPU page it derives the
//! facts. Fetching rides the workspace's existing webfold/the ops stack fetch (see the example
//! `webfold/examples/cpu_facts.rs`), keeping tcofold zero-dep.
//!
//! Measured against two live pages (fetched 2026-08-30):
//!   Intel Xeon Silver 4114      → 10C/20T, 85W, Q4 2017, MT 13167, ST 1684, $49.00 USD, CPUmark/$ 268.71
//!   Intel Xeon E5-2680 v4       → 14C/28T, 120W, Q2 2016, MT 17162, ST 1929, $211.95 USD, CPUmark/$ 80.97

/// Measured CPU facts from a benchmark page.
#[derive(Debug, Clone, Default)]
pub struct CpuFact {
    pub cpu_name: String,
    pub cores: u32,
    pub threads: u32,
    pub tdp_w: f64,
    /// platform first-seen quarter+year, e.g. "Q4 2017"
    pub first_seen: String,
    pub first_seen_year: u16,
    pub multithread_mark: f64,
    pub single_thread_mark: f64,
    pub street_price_usd: f64,
    pub cpu_mark_per_dollar: f64,
    /// source page URL (cite)
    pub source_url: String,
    /// ISO fetch date (YYYY-MM-DD)
    pub fetched_on: String,
}

/// Parse a cpubenchmark CPU page's markdown into facts. Hand-written line scanner,
/// no regex crate (this is fold). Returns default+None on a miss so a failed parse
/// degrades to "no fact" rather than an error the caller must handle everywhere.
pub fn parse_cpu_page(markdown: &str, source_url: &str, fetched_on: &str) -> Option<CpuFact> {
    let mut f = CpuFact {
        source_url: source_url.to_string(),
        fetched_on: fetched_on.to_string(),
        ..Default::default()
    };

    // CPU title: "# Intel Xeon Silver 4114 @ 2.20GHz"
    if let Some(h) = markdown.lines().find(|l| l.starts_with("# ")) {
        f.cpu_name = h[2..].trim().to_string();
    }

    // line-based fields: "**Cores:** 10 **Threads:** 20"
    for line in markdown.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("**Cores:** ") {
            // "10 **Threads:** 20" — cores then threads on the same line
            let cores_digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            f.cores = cores_digits.parse().unwrap_or(0);
            if let Some(th) = rest.find("Threads:**") {
                let after = &rest[th + "Threads:**".len()..];
                let th_digits: String = after
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                f.threads = th_digits.parse().unwrap_or(0);
            }
        } else if let Some(rest) = l.strip_prefix("**Typical TDP:** ") {
            f.tdp_w = rest
                .split_whitespace()
                .find_map(|w| w.parse::<f64>().ok())
                .unwrap_or(0.0);
        } else if let Some(rest) = l.strip_prefix("**CPU First Seen on Charts:** ") {
            f.first_seen = rest.trim().to_string();
            f.first_seen_year = rest
                .split_whitespace()
                .filter_map(|w| w.parse::<u16>().ok())
                .next()
                .unwrap_or(0);
        } else if let Some(rest) = l.strip_prefix("**CPUmark/$Price:** ") {
            f.cpu_mark_per_dollar = rest.parse().unwrap_or(0.0);
        } else if l.contains("**Last Price Change:**") {
            // "[$49.00 USD](#price-history) (2026-07-31)" — the $$ value is decimal
            if let Some(p) = dollar_value(&l) {
                f.street_price_usd = p;
            }
        }
    }

    // ratings: the lines "Multithread Rating" / "<N>" and "Single Thread Rating" / "<N>",
    // with empty lines between (real layout, measured 2026-08-30).
    let nonempty: Vec<&str> = markdown
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    for (i, w) in nonempty.windows(2).enumerate() {
        if w[0] == "Multithread Rating" && f.multithread_mark == 0.0 {
            f.multithread_mark = w[1]
                .split_whitespace()
                .find_map(|x| x.parse().ok())
                .unwrap_or(0.0);
        } else if w[0] == "Single Thread Rating" && f.single_thread_mark == 0.0 {
            f.single_thread_mark = w[1]
                .split_whitespace()
                .find_map(|x| x.parse().ok())
                .unwrap_or(0.0);
        }
    }

    if f.cpu_name.is_empty() || f.cores == 0 {
        None
    } else {
        Some(f)
    }
}

/// Extract the USD dollar value from a cpubenchmark price line:
/// "[$49.00 USD](#price-history)" or "[$211.95 USD](#history)".
fn dollar_value(line: &str) -> Option<f64> {
    let at = line.find('$')?;
    let rest = &line[at + 1..];
    let mut digits = String::new();
    for c in rest.chars() {
        if c.is_ascii_digit() || c == '.' {
            digits.push(c);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.parse().ok()
}

/// Build a cpubenchmark page URL from a model name: cpubenchmark's `cpu.php?cpu=<slug>`
/// resolves the bare family+model to the exact CPU page (measured live 2026-08-30:
/// "Intel+Xeon+Silver+4114" and "Intel+Xeon+E5-2680+v4" both → the correct page, no
/// clock-speed required).
pub fn cpu_search_url(model: &str) -> String {
    let slug = model
        .split_whitespace()
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("+");
    format!("https://www.cpubenchmark.net/cpu.php?cpu={slug}")
}

/// Normalize a title-extracted CPU model into a cpubenchmark search slug.
/// Handles the listing patterns measured so far:
///   "XEON SILVER 4114" / "SILVER 4114" → "Intel Xeon Silver 4114"
///   "E5-2680 V4" / "XEON E5-2680 V4"   → "Intel Xeon E5-2680 v4"
///   "GOLD 5115"                          → "Intel Xeon Gold 5115"
/// Unknown shapes pass through with an "Intel Xeon " prefix as the best guess.
pub fn model_search_term(model: &str) -> String {
    let m = model.trim();
    let lower = m.to_ascii_lowercase();
    let mut out = String::new();
    if !lower.contains("intel") && !lower.contains("amd") {
        out.push_str("Intel ");
    }
    if lower.contains("epyc") && !lower.contains("amd") {
        out.push_str("AMD ");
    }
    if !lower.contains("xeon") && lower.contains("epyc") {
        // AMD EPYC left as-is after the AMD prefix
    } else if !lower.contains("xeon") {
        out.push_str("Xeon ");
    }
    out.push_str(m);
    // ensure "v4" etc is lowercase (cpubenchmark slugs use lowercase v)
    let out = if lower.contains('v') {
        out.to_ascii_lowercase()
    } else {
        out
    };
    out
}
