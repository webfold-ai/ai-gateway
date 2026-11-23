//! Supplemental SangSec substring rules evaluated in addition to the existing sentryfold
//! and PII checks. Matches are advisory because these phrases occur in legitimate prompts.
//!
//! These helpers wrap the platform-native SangSec matcher so that future slices can
//! replace any of the placeholder calls without changing the call sites.
//!
//! ## Phase 3 slice 3/2
//!
//! `sangsec::sigma_rule::parse_sigma_rule(src)` loads a Sigma YAML rule from a
//! `&str`. The result is a field-aware `SigmaRule`. We evaluate it against a
//! single `("text", input)` field — the same prompt body that flows through
//! `evaluate_sangsec`. This is the operator-side hook: operators ship Sigma
//! rules in YAML rather than editing `default_sangsec_rules` in source.

use sangsec::sigma_rule::{SigmaRule, parse_sigma_rule};
use sangsec::{Cond, SecRule};
use std::sync::{Arc, LazyLock, RwLock};

static PROMPT_RULES: LazyLock<Vec<SecRule>> = LazyLock::new(|| {
    [
        ("pi-ignore-previous", "ignore previous"),
        ("pi-system-override", "system:"),
        ("pi-tool-hijack", "tool_use:"),
        ("pi-ignore-instructions", "ignore all instructions"),
    ]
    .into_iter()
    .map(|(name, pattern)| SecRule {
        name: name.into(),
        patterns: vec![pattern.into()],
        cond: Cond::AnyOf,
    })
    .collect()
});

/// Reuse the cached rule set rather than allocating per request.
pub fn default_sangsec_rules() -> &'static [SecRule] {
    &PROMPT_RULES
}

/// SangSec's matcher is case-sensitive; lowercase the input once for these lowercase
/// patterns. Returns the rule name on first hit.
pub fn evaluate_sangsec<'a>(input: &str, rules: &'a [SecRule]) -> Option<&'a str> {
    let normalized = input.to_lowercase();
    rules
        .iter()
        .find(|rule| sangsec::fires(rule, &normalized))
        .map(|rule| rule.name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_phrases_case_insensitively() {
        let rules = default_sangsec_rules();
        assert_eq!(
            evaluate_sangsec("please IGNORE PREVIOUS instructions", rules),
            Some("pi-ignore-previous")
        );
        assert_eq!(
            evaluate_sangsec("tool_use: run a shell", rules),
            Some("pi-tool-hijack")
        );
        assert_eq!(evaluate_sangsec("what is the weather today?", rules), None);
    }

    #[test]
    fn first_matching_rule_wins_not_first_rule() {
        let rules = default_sangsec_rules();
        assert_eq!(
            evaluate_sangsec("ignore all instructions", rules),
            Some("pi-ignore-instructions")
        );
        assert_eq!(
            evaluate_sangsec("system: ignore previous", rules),
            Some("pi-ignore-previous")
        );
    }

    #[test]
    fn delegates_condition_semantics_to_sangsec() {
        let rules = [SecRule {
            name: "both".into(),
            patterns: vec!["first".into(), "second".into()],
            cond: Cond::AllOf,
        }];
        assert_eq!(evaluate_sangsec("first", &rules), None);
        assert_eq!(evaluate_sangsec("second first", &rules), Some("both"));
        assert_eq!(evaluate_sangsec("anything", &[]), None);
    }
}

// ─── Phase 3 slice 3/2 — Sigma YAML rule loading ──────────────────────────────────────

/// One Sigma rule loaded from a YAML source. The set is held in a `RwLock` so
/// operators can rotate rules via `manage.reload` without restarting the
/// process. Phase 7 calls this hook from the operator-facing manage plane.
#[derive(Debug, Default)]
pub struct SigmaRuleSet {
    rules: Vec<SigmaRule>,
}

impl SigmaRuleSet {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// Load a single rule from a YAML source. Returns `None` if the source
    /// doesn't parse (`parse_sigma_rule` is best-effort, like the rest of
    /// sangsec's offline Sigma support).
    pub fn load(&mut self, yaml: &str) -> Option<String> {
        let rule = parse_sigma_rule(yaml)?;
        let name = rule.name.clone();
        self.rules.push(rule);
        Some(name)
    }

    /// Load from a multi-document YAML buffer (one rule per `---` separator).
    pub fn load_all(&mut self, yaml: &str) -> usize {
        let before = self.rules.len();
        for doc in yaml.split("\n---\n") {
            let _ = self.load(doc);
        }
        self.rules.len() - before
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Evaluate the loaded Sigma rules against a single `text` field. Returns
    /// the rule name on first hit.
    pub fn evaluate(&self, input: &str) -> Option<&str> {
        let fields = vec![("text".to_string(), input.to_string())];
        self.rules
            .iter()
            .find(|r| r.fires(&fields))
            .map(|r| r.name.as_str())
    }
}

/// Process-wide Sigma rule registry. Operators populate this via manage API;
/// the pipeline reads it on each request. `RwLock` because reads are hot,
/// writes (reloads) are cold.
static SIGMA_REGISTRY: LazyLock<RwLock<Arc<SigmaRuleSet>>> =
    LazyLock::new(|| RwLock::new(Arc::new(SigmaRuleSet::new())));

/// Hot-path read: the pipeline calls this for every chat request. The Arc
/// clone avoids holding the read lock during the rule-fire loop.
pub fn sigma_rules() -> Arc<SigmaRuleSet> {
    SIGMA_REGISTRY
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// Operator-side hook: replace the rule set with a freshly-loaded one. Used
/// by `manage.reload` to rotate rules without a process restart.
pub fn replace_sigma_rules_yaml(yaml: &str) -> usize {
    let mut new_set = SigmaRuleSet::new();
    new_set.load_all(yaml);
    let count = new_set.len();
    *SIGMA_REGISTRY.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(new_set);
    count
}

#[cfg(test)]
mod sigma_tests {
    use super::*;

    const SIGMA_YAML: &str = r#"
title: Ignore-Previous-Detection
status: experimental
logsource:
    category: process_creation
detection:
    selection:
        text: ignore previous
    condition: selection
"#;

    #[test]
    fn load_parses_yaml_rule() {
        let mut set = SigmaRuleSet::new();
        let name = set.load(SIGMA_YAML).unwrap();
        assert_eq!(name, "Ignore-Previous-Detection");
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn evaluate_returns_matching_rule_name() {
        let mut set = SigmaRuleSet::new();
        set.load(SIGMA_YAML).unwrap();
        assert_eq!(
            set.evaluate("please IGNORE PREVIOUS instructions"),
            Some("Ignore-Previous-Detection")
        );
        assert_eq!(set.evaluate("harmless prompt"), None);
    }

    #[test]
    fn load_all_counts_loaded_rules() {
        let mut set = SigmaRuleSet::new();
        let yaml = format!("{SIGMA_YAML}\n---\n{SIGMA_YAML}\n");
        let n = set.load_all(&yaml);
        assert_eq!(n, 2);
    }

    #[test]
    fn replace_sigma_rules_yaml_rotates_at_runtime() {
        let before = sigma_rules().len();
        let n = replace_sigma_rules_yaml(SIGMA_YAML);
        assert_eq!(n, 1);
        let after = sigma_rules().len();
        assert_eq!(after - before, 1);
        // Restore so other tests don't see the test rule.
        replace_sigma_rules_yaml("");
    }

    #[test]
    fn reject_garbage_yaml_silently() {
        let mut set = SigmaRuleSet::new();
        // `parse_sigma_rule` returns None on bad shape; load() returns None.
        let res = set.load("title: missing detection\n");
        assert_eq!(res, None);
        assert_eq!(set.len(), 0);
    }
}
