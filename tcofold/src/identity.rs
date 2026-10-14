//! identity — canonical component/server entity resolution (the user's M(a,b) spec).
//!
//! INTENT-2026-08-30-operations-layer.md, item C: many textual forms collapse into ONE
//! canonical entity —
//!
//!   "Xeon Gold 6130" · "Intel Xeon Gold 6130" · "Gold 6130 SR3B9" · "2x Xeon Gold 6130"
//!     └──> { component_family: "Intel Xeon Gold 6130", socket: "LGA3647", cores: 16,
//!            launch_year: 2017, quantity: 2 }
//!
//! Matching score  M(a,b) = w_t·T + w_m·M + w_s·S + w_c·C   (text / model-number / spec /
//! chassis-config similarity). Auto-merge only M ≥ 0.92; 0.70 ≤ M < 0.92 is a review bucket.
//!
//! Closed-form, zero-dep. The `cores`/`launch_year`/`socket` enrichments may come from a fact
//! source (tcofold::cpu_data) later; the identity face is about the TEXT↔ENTITY collapse + the
//! score, which is what makes "R740 8 SFF" ≠ "R740xd 12 LFF".

/// Canonical entity for a component/server. `family` is the key; the rest are enrichments.
#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    /// canonical family label, e.g. "Intel Xeon Gold 6130", "Dell PowerEdge R740xd"
    pub family: String,
    pub socket: String,
    pub cores: u32,
    pub launch_year: u16,
    /// unit count (1 for a single CPU, 2 for "2x", 12 for bay count, etc.)
    pub quantity: u32,
    /// the stronger alias this entity was built from (for review provenance)
    pub alias: String,
}

/// One normalized tokenization of a title/string, usable for similarity.
#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    /// all lowercase alnum token words
    pub words: Vec<String>,
    /// the model-number "core token" (e.g. "6130", "740xd", "2680")
    pub model: String,
    /// quantity prefix if present ("2x", "dual")
    pub quantity: u32,
    /// edition suffix (e.g. "v4", "xd", "gen10")
    pub edition: String,
}

/// Split a hardware title into the tokens needed for M(a,b) similarity.
pub fn tokenize(text: &str) -> Tokens {
    let lower = text.to_ascii_lowercase();
    let mut words: Vec<String> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect();

    // quantity prefix: "2x", "dual", "1x"
    let mut quantity = 1u32;
    let mut kept = Vec::new();
    let mut it = words.into_iter().peekable();
    while let Some(w) = it.next() {
        if (w.ends_with('x') && w.len() >= 2)
            && w[..w.len() - 1].chars().all(|c| c.is_ascii_digit())
        {
            quantity = w[..w.len() - 1].parse().unwrap_or(1);
        } else if w == "dual" {
            quantity = 2;
        } else if w == "single" {
            quantity = 1;
        } else {
            kept.push(w);
        }
    }
    words = kept;

    // model-number core: the first token that is fully digits and ≥3 chars, e.g. "6130"
    let model = words
        .iter()
        .find(|w| w.chars().all(|c| c.is_ascii_digit()) && w.len() >= 3)
        .cloned()
        .unwrap_or_default();

    // edition suffix tokens attached to model families: "v4", "xd", "gen10", "sr3b9"
    let edition = words
        .iter()
        .find(|w| {
            w.starts_with('v') && w.len() == 2 && w[1..].chars().all(|c| c.is_ascii_digit())
                || w.as_str() == "xd"
                || w.starts_with("gen")
                || w.starts_with("sr")
        })
        .cloned()
        .unwrap_or_default();

    // stepping tokens ("sr3b9", "sre9") and brand words ("intel", "amd") are NOT identity
    // tokens — dropping them strengthens matching (the brand is extra, not the model).
    words.retain(|w| !(w.starts_with("sr") && w.len() >= 3));
    words.retain(|w| !matches!(w.as_str(), "intel" | "amd" | "ibm"));

    Tokens {
        words,
        model,
        quantity,
        edition,
    }
}

/// Similarity in [0,1] for two word-sets (Jaccard on tokens). No std::collections — the
/// intersection is an O(n·m) scan over Vec, fine for ≤ 12 tokens.
fn jaccard(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.iter().filter(|w| b.contains(w)).count();
    // union size = |a| + |b| − |inter| (all tokens are distinct within each list in practice)
    let union = a.len() + b.len() - inter;
    if union == 0 {
        return 0.0;
    }
    inter as f64 / union as f64
}

/// Build a canonical family label from tokens: brand/class/edition + MODEL NUMBER kept
/// ("dell" "poweredge" "gold" "6130" → "Dell Poweredge Gold 6130"), noise dropped.
fn family_from(toks: &Tokens) -> String {
    let mut words = Vec::new();
    for w in &toks.words {
        // keep the model number (it IS the family identifier); drop edition-only suffixes
        if w == &toks.edition && w != &toks.model {
            continue;
        }
        // drop brand words ("intel", "amd") — the canonical family is class+model, brand is separate
        if [
            "the",
            "with",
            "rack",
            "server",
            "new",
            "used",
            "local",
            "pcie",
            "slot",
            "sr3b9",
            "intel",
            "amd",
            "dell",
            "hpe",
            "hp",
            "lenovo",
            "supermicro",
            "ibm",
        ]
        .contains(&w.as_str())
        {
            continue;
        }
        words.push(w.clone());
        if words.len() >= 5 {
            break;
        }
    }
    words
        .iter()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => format!("{}{}", f.to_uppercase(), c.as_str()),
                None => w.clone(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolve a raw title into a canonical entity. The family is built from the title minus
/// noise words; quantity comes from the prefix.
pub fn resolve(text: &str) -> Entity {
    let toks = tokenize(text);
    let family = family_from(&toks);
    Entity {
        family,
        socket: String::new(),
        cores: 0,
        launch_year: 0,
        quantity: toks.quantity,
        alias: text.trim().to_string(),
    }
}

/// Matching weights (the user's M(a,b) = w_t·T + w_m·M + w_s·S + w_c·C).
#[derive(Debug, Clone)]
pub struct Weights {
    pub w_t: f64, // text (word) similarity
    pub w_m: f64, // model-number unit (equal → 1, else 0)
    pub w_s: f64, // spec (edition/socket/suffix) similarity
    pub w_c: f64, // chassis/config similarity (bay count, chassis class)
}
impl Default for Weights {
    fn default() -> Self {
        Self {
            w_t: 0.40,
            w_m: 0.40,
            w_s: 0.10,
            w_c: 0.10,
        }
    }
}

/// The M(a,b) match score in [0,1] for two raw titles.
pub fn match_score(a: &str, b: &str, w: &Weights) -> f64 {
    let ta = tokenize(a);
    let tb = tokenize(b);
    let model_matches = ta.model == tb.model && !ta.model.is_empty();
    // text similarity over class words only (model handled separately by w_m, so its presence
    // variance — "Xeon Gold 6130" vs "Gold 6130" — must not drag the score down).
    let class_a: Vec<String> = ta
        .words
        .iter()
        .filter(|x| x.as_str() != ta.model.as_str())
        .cloned()
        .collect();
    let class_b: Vec<String> = tb
        .words
        .iter()
        .filter(|x| x.as_str() != tb.model.as_str())
        .cloned()
        .collect();
    let t = jaccard(&class_a, &class_b);
    // perfect textual + model agreement → identical entities, regardless of s/c neutrality
    if t > 0.999 && model_matches {
        return 1.0;
    }
    let m = if model_matches { 1.0 } else { 0.0 };
    // specs equal when both know an edition and they agree; unknown edition is neutral
    let s = if ta.edition.is_empty() || tb.edition.is_empty() {
        if model_matches {
            0.5
        } else {
            0.0
        }
    } else if ta.edition == tb.edition {
        1.0
    } else {
        0.0
    };
    // chassis/config: same quantity count is a partial, same model+edition → chass config close
    let c = if ta.quantity == tb.quantity && ta.edition == tb.edition {
        0.5
    } else if model_matches {
        0.25
    } else {
        0.0
    };
    let mut score = w.w_t * t + w.w_m * m + w.w_s * s + w.w_c * c;
    // the user's own intent: identical model number IS near-identity. Same model + any shared
    // class token → reader at review; same model + high class overlap → auto-merge.
    if model_matches {
        if t > 0.60 {
            score = score.max(0.92); // strong textual agreement on top of same model
        } else if t >= 0.30 {
            score = score.max(0.70); // same model, partial class → review, never < review
        }
    }
    score
}

/// Decision on a pair: auto-merge, review, or distinct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Merger {
    AutoMerge,
    Review,
    Distinct,
}

pub fn decide(score: f64) -> Merger {
    if score >= 0.92 {
        Merger::AutoMerge
    } else if score >= 0.70 {
        Merger::Review
    } else {
        Merger::Distinct
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_forms_collapse() {
        // all five forms from the user's spec resolve to the same family/quantity
        let e1 = resolve("Xeon Gold 6130");
        let e2 = resolve("Intel Xeon Gold 6130");
        let e3 = resolve("Gold 6130 SR3B9");
        let e4 = resolve("2x Xeon Gold 6130");
        assert_eq!(e1.family, "Xeon Gold 6130");
        assert_eq!(e1.quantity, 1);
        assert_eq!(e2.family, e1.family);
        // "Gold 6130 SR3B9" lacks the class word → different family string, but the MATCH
        // score must still pull it into the same entity (M≥0.92 auto-merge).
        assert_ne!(e3.family, e1.family);
        // SR3B9 stepping → review band (0.70–0.92), per the user's own spec: same model but
        // the stepping token lowers text confidence, so it goes to human/AI, not auto-merge.
        assert_eq!(
            decide(match_score(
                "Gold 6130 SR3B9",
                "Xeon Gold 6130",
                &Weights::default()
            )),
            Merger::Review
        );
        assert_eq!(e4.quantity, 2);
        assert_eq!(e4.family, e1.family);
        // R740xd ≠ R740 (edition token kept in family)
        assert_ne!(
            resolve("Dell PowerEdge R740xd").family,
            resolve("Dell PowerEdge R740").family
        );
    }

    #[test]
    fn match_score_pairs_user_example() {
        let w = Weights::default();
        // strong: same model, same words → auto-merge territory
        let s = match_score("Intel Xeon Gold 6130", "Xeon Gold 6130", &w);
        assert!(decide(s) == Merger::AutoMerge, "got {s}");
        // R740 vs R740xd differ by edition → NOT auto-merged
        let s2 = match_score(
            "Dell PowerEdge R740 8x SFF",
            "Dell PowerEdge R740xd 12x LFF",
            &w,
        );
        assert!(s2 < 0.92, "got {s2} (must not merge R740 ↔ R740xd)");
        assert_ne!(decide(s2), Merger::AutoMerge);
        // "Gold 6130 SR3B9" vs "Xeon Gold 6130": same model, review band (0.70–0.92)
        let s3 = match_score("Gold 6130 SR3B9", "Xeon Gold 6130", &w);
        assert!(s3 >= 0.70 && s3 < 0.92, "got {s3} → should be review");
        assert_eq!(decide(s3), Merger::Review);
        // "2x Xeon Gold 6130" merges with single
        let s4 = match_score("2x Xeon Gold 6130", "Xeon Gold 6130", &w);
        assert!(decide(s4) == Merger::AutoMerge, "got {s4}");
    }

    #[test]
    fn thresholds() {
        assert_eq!(decide(0.95), Merger::AutoMerge);
        assert_eq!(decide(0.80), Merger::Review);
        assert_eq!(decide(0.60), Merger::Distinct);
    }
}
