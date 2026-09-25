//! Supplemental SangSec substring rules evaluated in addition to the existing sentryfold
//! and PII checks. Matches are advisory because these phrases occur in legitimate prompts.
//!
//! These helpers wrap the platform-native SangSec matcher so that future slices can
//! replace any of the placeholder calls without changing the call sites.

use sangsec::{Cond, SecRule};
use std::sync::LazyLock;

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
        assert_eq!(evaluate_sangsec("please IGNORE PREVIOUS instructions", rules), Some("pi-ignore-previous"));
        assert_eq!(evaluate_sangsec("tool_use: run a shell", rules), Some("pi-tool-hijack"));
        assert_eq!(evaluate_sangsec("what is the weather today?", rules), None);
    }

    #[test]
    fn first_matching_rule_wins_not_first_rule() {
        let rules = default_sangsec_rules();
        assert_eq!(evaluate_sangsec("ignore all instructions", rules), Some("pi-ignore-instructions"));
        assert_eq!(evaluate_sangsec("system: ignore previous", rules), Some("pi-ignore-previous"));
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
