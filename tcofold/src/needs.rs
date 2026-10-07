//! needs — the category-driven buy/don't-buy index.
//!
//! Two separable halves, both zero-dep (line formats, no serde):
//!
//! 1. **Needs** — a watchlist file describing what we will buy, per category. Each category
//!    has search queries, a ready-cost ceiling, an allowlist of tech we specifically want
//!    (Mellanox/ConnectX, 10GbE, SBX, MS-01…), a minimum spec floor, and reject words.
//!    Edit the file → the verdicts over the *same* observations change. Needs are mutable.
//!
//! 2. **Observations** — an ever-appended dated ledger of what eBay showed us. Append-only,
//!    timeless, never rewritten. Market stats (median, recency-weighted median per the seed
//!    `P̂ = weighted_median(P_j, e^{−γ·Δt_j}·similarity_j)`) are computed FROM the ledger.
//!
//! The verdict is `f(needs, observation)` — a pure function. So "what we will/won't buy,
//! changing with time" is exactly: append forever, edit needs, re-decide.

use std::path::Path;

/// One category of hardware we watch (or don't).
#[derive(Debug, Clone, Default)]
pub struct Category {
    pub name: String,
    /// eBay AU query terms (each run through the chromium SRP fetch)
    pub queries: Vec<String>,
    /// ready cost (price+delivery) ceiling in AUD
    pub max_ready_aud: f64,
    /// required tech substrings (e.g. "mellanox", "connectx", "10gbe", "ms-01")
    pub require_tech: Vec<String>,
    /// min spec floor — ram_gb when a spec parse yields it
    pub min_ram_gb: u32,
    /// reject substrings (broken, for parts, untested, pulls)
    pub reject_words: Vec<String>,
    /// acquisition channel: refurbisher | auction | itad | parts-dealer | private | retailer
    pub channel: String,
}

/// One dated row in the observations ledger.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    pub date: String, // YYYY-MM-DD
    pub category: String,
    pub query: String,
    pub item_id: String,
    pub price_aud: f64,
    pub delivery_aud: f64,
    pub condition: String,
    pub title: String,
    pub image_url: String,
    pub purchase_type: String, // Buy It Now | or Best Offer | auction
    pub watchers: u32,
    pub seller: String,
    pub seller_score: f64,         // feedback %
    pub source_channel: String, // refurbisher | auction | itad | parts-dealer | private | retailer
    pub valuation_version: String, // reproducibility: which model ran when scored (trailing, optional)
    pub evidence_snapshot: String, // pointer to an archived page/screenshot (trailing, optional)
}

impl Observation {
    pub fn ready_aud(&self) -> f64 {
        self.price_aud + self.delivery_aud
    }
}

/// Parse a needs file. Line format:
///
///   [category-name]
///   query=<ebay search term>            (repeatable)
///   max_ready_aud=<float>
///   require=<tech substring>            (repeatable; AND semantics)
///   min_ram_gb=<int>
///   reject=<substring>                  (repeatable)
///
/// Blank lines and '#' comments ignored. Sections delimit categories.
pub fn parse_needs(text: &str) -> Vec<Category> {
    let mut cats: Vec<Category> = Vec::new();
    let mut cur: Option<Category> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(c) = cur.take() {
                cats.push(c);
            }
            cur = Some(Category {
                name: line[1..line.len() - 1].trim().to_string(),
                ..Default::default()
            });
            continue;
        }
        if let Some(c) = cur.as_mut() {
            if let Some(v) = line.strip_prefix("query=") {
                c.queries.push(v.trim().to_string());
            } else if let Some(v) = line.strip_prefix("max_ready_aud=") {
                c.max_ready_aud = v.trim().parse().unwrap_or(0.0);
            } else if let Some(v) = line.strip_prefix("require=") {
                c.require_tech.push(v.trim().to_lowercase());
            } else if let Some(v) = line.strip_prefix("min_ram_gb=") {
                c.min_ram_gb = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("channel=") {
                c.channel = v.trim().to_ascii_lowercase();
            } else if let Some(v) = line.strip_prefix("reject=") {
                c.reject_words.push(v.trim().to_lowercase());
            }
        }
    }
    if let Some(c) = cur.take() {
        cats.push(c);
    }
    cats
}

/// Serialize one observation line to the ledger (append-only).
/// date|category|item_id|query|price|delivery|condition|title|image_url|purch|watchers|seller|score|channel|version|evidence
pub fn obs_to_line(o: &Observation) -> String {
    let esc = |s: &str| s.replace('|', "\\|").replace('\n', " ");
    format!(
        "{}|{}|{}|{}|{:.2}|{:.2}|{}|{}|{}|{}|{}|{}|{:.1}|{}|{}|{}",
        o.date,
        esc(&o.category),
        o.item_id,
        esc(&o.query),
        o.price_aud,
        o.delivery_aud,
        esc(&o.condition),
        esc(&o.title),
        esc(&o.image_url),
        esc(&o.purchase_type),
        o.watchers,
        esc(&o.seller),
        o.seller_score,
        esc(&o.source_channel),
        esc(&o.valuation_version),
        esc(&o.evidence_snapshot),
    )
}

/// Parse a ledger line back into an Observation.
pub fn obs_from_line(line: &str) -> Option<Observation> {
    let parts: Vec<String> = split_escaped(line);
    if parts.len() < 8 {
        return None;
    }
    let price = parts[4].parse().ok()?;
    let delivery = parts[5].parse().ok()?;
    let image = parts.get(8).cloned().unwrap_or_default();
    let purch = parts.get(9).cloned().unwrap_or_default();
    let watchers = parts.get(10).and_then(|w| w.parse().ok()).unwrap_or(0);
    let seller = parts.get(11).cloned().unwrap_or_default();
    let seller_score = parts.get(12).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let source_channel = parts.get(13).cloned().unwrap_or_default();
    // trailing fields are optional (older ledgers lack them) — backward compatible
    let valuation_version = parts.get(14).cloned().unwrap_or_default();
    let evidence_snapshot = parts.get(15).cloned().unwrap_or_default();
    Some(Observation {
        date: parts[0].to_string(),
        category: parts[1].to_string(),
        item_id: parts[2].to_string(),
        query: parts[3].to_string(),
        price_aud: price,
        delivery_aud: delivery,
        condition: parts[6].to_string(),
        title: parts[7].to_string(),
        image_url: image,
        purchase_type: purch,
        watchers,
        seller,
        seller_score,
        source_channel,
        valuation_version,
        evidence_snapshot,
    })
}

/// Split on unescaped pipes.
fn split_escaped(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '|' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

/// Market stats over the observations of one category: count, min/median/max ready price,
/// and the seed's recency-weighted median (P̂ = weighted_median(P_j, e^{−γ·Δt_j}·similarity_j)).
/// `today` is the reference date; γ is the recency decay per year.
#[derive(Debug, Clone, Default)]
pub struct MarketStats {
    pub n: usize,
    pub min_aud: f64,
    pub p10_aud: f64,
    pub median_aud: f64,
    pub p90_aud: f64,
    pub max_aud: f64,
    pub recent_median_aud: f64,
}

/// Median + percentiles of the ready prices (cheap O(n log n) — sort a Vec of f64).
fn sorted_prices(obs: &[&Observation]) -> Vec<f64> {
    let mut v: Vec<f64> = obs
        .iter()
        .map(|o| o.ready_aud())
        .filter(|x| *x > 0.0)
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v
}

pub fn market_stats(obs: &[&Observation], today: &str, gamma: f64) -> MarketStats {
    let mut s = MarketStats {
        n: obs.len(),
        ..Default::default()
    };
    let mut prices = sorted_prices(obs);
    if prices.is_empty() {
        return s;
    }
    s.min_aud = prices[0];
    s.max_aud = *prices.last().unwrap();
    let pct = |p: f64| prices[((prices.len() as f64 * p / 100.0) as usize).min(prices.len() - 1)];
    s.p10_aud = pct(10.0);
    s.median_aud = pct(50.0);
    s.p90_aud = pct(90.0);

    // recency-weighted median: weight = e^{−γ·Δt_years}, then take the weighted median.
    let ref_year = year_of(today);
    let mut weighted: Vec<(f64, f64)> = prices
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let dt_years = obs[i]
                .date
                .split('-')
                .next()
                .and_then(|y| y.parse::<f64>().ok())
                .map(|y| (ref_year - y).max(0.0))
                .unwrap_or(0.0);
            (*p, (-gamma * dt_years).exp())
        })
        .collect();
    weighted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let total: f64 = weighted.iter().map(|(_, w)| w).sum();
    if total <= 0.0 {
        s.recent_median_aud = s.median_aud;
        return s;
    }
    let mut acc = 0.0;
    for (p, w) in &weighted {
        acc += w;
        if acc >= total / 2.0 {
            s.recent_median_aud = *p;
            break;
        }
    }
    // reset: this is median(s), not last
    let _ = &mut prices;
    s
}

fn year_of(date: &str) -> f64 {
    date.split('-')
        .next()
        .and_then(|y| y.parse::<f64>().ok())
        .unwrap_or(2026.0)
}

/// The buy/don't-buy verdict for one observation under the current needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Buy(String),
    NoBuy(String),
}

/// Classify an observation against a category's rules. Pure: given the same inputs the same
/// verdict; the *rules* change, the ledger never does.
pub fn verdict(cat: &Category, obs: &Observation, spec: &crate::spec::ServerSpec) -> Verdict {
    let t = obs.title.to_lowercase();
    // reject words first
    for r in &cat.reject_words {
        if t.contains(r) {
            return Verdict::NoBuy(format!("reject word '{}' in title", r));
        }
    }
    // price ceiling on ready cost
    if obs.ready_aud() > cat.max_ready_aud {
        return Verdict::NoBuy(format!(
            "ready AU${:.2} > ceiling AU${:.2}",
            obs.ready_aud(),
            cat.max_ready_aud
        ));
    }
    // required tech — all must appear (title OR spec claims the tech)
    if !cat.require_tech.is_empty() {
        let mut missing = Vec::new();
        for need in &cat.require_tech {
            let present = t.contains(need)
                || spec
                    .cpu_model
                    .as_ref()
                    .map(|m| m.value.to_lowercase().contains(need))
                    .unwrap_or(false)
                || spec
                    .gpu_field
                    .as_ref()
                    .map(|g| g.value.to_lowercase().contains(need))
                    .unwrap_or(false);
            if !present {
                missing.push(need.clone());
            }
        }
        if !missing.is_empty() {
            return Verdict::NoBuy(format!("missing required tech: {:?}", missing));
        }
    }
    // spec floor
    if cat.min_ram_gb > 0 && spec.ram_gb > 0 && spec.ram_gb < cat.min_ram_gb {
        return Verdict::NoBuy(format!(
            "RAM {}GB < floor {}GB",
            spec.ram_gb, cat.min_ram_gb
        ));
    }
    Verdict::Buy(format!(
        "ready AU${:.2} under ceiling; {}{}{}",
        obs.ready_aud(),
        if spec.ram_gb > 0 {
            format!("{}GB RAM ", spec.ram_gb)
        } else {
            String::new()
        },
        if spec.cpu_count > 0 {
            format!(
                "{}{} ",
                spec.cpu_count,
                spec.cpu_model
                    .as_ref()
                    .map(|m| format!("×{}", m.value))
                    .unwrap_or_default()
            )
        } else {
            String::new()
        },
        if spec.core_efficiency_class != crate::spec::CoreClass::Unknown {
            format!("({:?})", spec.core_efficiency_class)
        } else {
            String::new()
        },
    ))
}

/// Append one observation to the ledger (create parent dirs).
pub fn append_observation(path: &Path, obs: &Observation) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(f, "{}", obs_to_line(obs))?;
    Ok(())
}

/// Read all observations from the ledger (missing file → empty).
pub fn read_observations(path: &Path) -> Vec<Observation> {
    std::fs::read_to_string(path)
        .map(|s| s.lines().filter_map(obs_from_line).collect())
        .unwrap_or_default()
}

/// Convenience: filter ledger rows to one category.
pub fn for_category<'a>(obs: &'a [Observation], cat: &str) -> Vec<&'a Observation> {
    obs.iter().filter(|o| o.category == cat).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obs_round_trip_enriched() {
        // the enriched schema: image_url, purchase_type, watchers, seller, seller_score
        let o = Observation {
            date: "2026-08-30".into(),
            category: "mini-pc-sff".into(),
            query: "ms-01".into(),
            item_id: "1234567890".into(),
            price_aud: 879.95,
            delivery_aud: 0.0,
            condition: "Brand new".into(),
            title: "MINISFORUM MS-01-S1260 | i.ebayimg thumb".into(),
            image_url: "https://i.ebayimg.com/images/g/mDIAAeSwz-BqcbTl/s-l500.webp".into(),
            purchase_type: "Buy It Now".into(),
            watchers: 12,
            seller: "procrafts_6".into(),
            seller_score: 99.2,
            source_channel: "ebay".into(),
            valuation_version: "tcofold-0.1".into(),
            evidence_snapshot: String::new(),
        };
        let line = obs_to_line(&o);
        let back = obs_from_line(&line).expect("parse back");
        assert_eq!(back.item_id, o.item_id);
        assert_eq!(back.price_aud, o.price_aud);
        assert_eq!(back.image_url, o.image_url);
        assert_eq!(back.purchase_type, o.purchase_type);
        assert_eq!(back.watchers, 12);
        assert_eq!(back.seller, "procrafts_6");
        assert!((back.seller_score - 99.2).abs() < 1e-6);
        assert_eq!(back.source_channel, "ebay");
        // pipe in a field must survive
        let o2 = Observation {
            title: "pipe | in title".into(),
            ..o.clone()
        };
        let back2 = obs_from_line(&obs_to_line(&o2)).unwrap();
        assert_eq!(back2.title, "pipe | in title");
        // channel survives its own escape if it ever carries a pipe (it won't here)
        let o3 = Observation {
            source_channel: "parts-dealer".into(),
            ..o.clone()
        };
        let back3 = obs_from_line(&obs_to_line(&o3)).unwrap();
        assert_eq!(back3.source_channel, "parts-dealer");
        let back3b = obs_from_line(&obs_to_line(&o3)).unwrap();
        assert_eq!(back3b.title, o.title);
    }

    #[test]
    fn needs_channel_directive_parses() {
        let text = "[au-auction]\nquery=grays.com server\nmax_ready_aud=900\nchannel=auction\n";
        let cats = parse_needs(text);
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].channel, "auction");
        assert_eq!(cats[0].queries, vec!["grays.com server".to_string()]);
    }
}
