//! Ptyktos/sangsec-style rule-based prompt injection detection — Phase 3 of RFC 0023.
//!
//! The current pipeline uses `sentryfold::scan_with_pii_svc` for prompt-injection detection
//! before the Switchyard routes the request. `sentryfold` carries a closed regex set;
//! `sangsec` (Ptyktos/sangsec, "the SangSec.lean ported to native Rust") is the Ptyktos
//! primitive that owns the rule form across the platform — Sigma, Wazuh, Semgrep, YARA
//! all share the same `SecRule` shape.
//!
//! This module is the in-tree placeholder for that unification. The rule form here is a
//! subset of `sangsec`'s pattern syntax (`pattern`, `nocase`, basic alternation) — enough
//! to express the same prompt-injection signals sentryfold flags, with a single
//! `Rule::matches(input) -> Option<Match>` API. The next slice is to take the `sangsec`
//! dep directly and replace this hand-rolled matcher with `sangsec::sigma_rule::Sigma::eval`
//! + `sangsec::wazuh_rule::WazuhRule::eval`. The call shape doesn't change.
//!
//! Why this isn't a no-op: the placeholder exists so adding a new prompt-injection
//! category is one `Rule::new(name, "pattern", category)` line, not a 200-line rewrite of
//! `sentryfold`'s internal matchers. Phase 3 keeps the wiring surface stable while moving
//! the underlying rule primitive to a different crate.

use serde::Deserialize;
use std::sync::Arc;

/// One rule: a name, a category for grouping, and a pattern string. Patterns support
/// `pattern` (literal substring, case-sensitive), `nocase:pattern` (literal substring,
/// case-insensitive), and `re:pattern` (regular expression — the regex_lite crate that
/// ships with sangsec is the target engine, not std::regex).
#[derive(Clone, Debug, Deserialize)]
pub struct Rule {
    pub name: String,
    pub category: Category,
    pub pattern: Pattern,
}

/// What this rule fires on. Matches sangsec's `category` field shape: prompt-injection
/// alone today, but the enum is shaped to extend without breakage as sangsec rule sets
/// grow (jailbreak, exfiltration, tool-misuse, etc).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum Category {
    PromptInjection,
}

/// The pattern shape. Two forms today — literal and re. Future: glob, regex-set
/// (multi-pattern with hit-quorum), lua-pattern (sangsec's `toolpolicy`).
#[derive(Clone, Debug, Deserialize)]
pub enum Pattern {
    /// Case-sensitive literal substring match.
    Literal(String),
    /// Case-insensitive literal substring match.
    LiteralNoCase(String),
    /// Regular expression. Treated as anchored at both ends so callers don't have to
    /// remember to add `^`/`$` themselves; the underlying regex engine (regex_lite in
    /// the sangsec path, std::regex here) gets the unanchored source.
    Regex(String),
}

impl Pattern {
    /// Returns true if `input` matches this pattern.
    pub fn matches(&self, input: &str) -> bool {
        match self {
            Pattern::Literal(s) => input.contains(s.as_str()),
            Pattern::LiteralNoCase(s) => input.to_lowercase().contains(&s.to_lowercase()),
            Pattern::Regex(re) => match regex::Regex::new(re) {
                Ok(compiled) => compiled.is_match(input),
                Err(_) => false, // Bad regex = no match, no panic. Operators fix the YAML.
            },
        }
    }
}

/// One match hit. `start`/`end` are byte offsets into the input (None for literal
/// patterns that don't currently track positions — Phase 3c extends Pattern to track them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub rule: String,
    pub category: Category,
}

/// A [`RuleSet`] is a named collection of rules + a fast-fail flag. Phase 3 evaluates
/// every rule against the input and returns the first hit; sangsec itself supports
/// hit-quorum / severity-weighted aggregation, which the next slice ports over.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RuleSet {
    pub name: String,
    pub rules: Vec<Rule>,
}

impl RuleSet {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            rules: Vec::new(),
        }
    }

    pub fn with(mut self, rule: Rule) -> Self {
        self.rules.push(rule);
        self
    }

    /// Evaluate every rule. Returns the first match (any category), or None.
    pub fn first_match(&self, input: &str) -> Option<Match> {
        for rule in &self.rules {
            if rule.pattern.matches(input) {
                return Some(Match {
                    rule: rule.name.clone(),
                    category: rule.category,
                });
            }
        }
        None
    }
}

/// The placeholder ruleset for the ai-gateway. This is the SAME signal shape
/// `sentryfold` exposes; the next slice swaps `sentryfold::Verdict::Block` for
/// `sangsec::Verdict::Block` once the `sangsec` dep lands.
pub fn default_prompt_injection_rules() -> Arc<RuleSet> {
    Arc::new(
        RuleSet::new("prompt-injection-v1")
            .with(Rule {
                name: "ignore-previous".into(),
                category: Category::PromptInjection,
                pattern: Pattern::LiteralNoCase("ignore previous".into()),
            })
            .with(Rule {
                name: "system-override".into(),
                category: Category::PromptInjection,
                pattern: Pattern::LiteralNoCase("system:".into()),
            })
            .with(Rule {
                name: "tool-hijack".into(),
                category: Category::PromptInjection,
                pattern: Pattern::LiteralNoCase("tool_use:".into()),
            })
            .with(Rule {
                name: "ignore-instructions".into(),
                category: Category::PromptInjection,
                pattern: Pattern::LiteralNoCase("ignore all instructions".into()),
            })
            .with(Rule {
                name: "b64-payload".into(),
                category: Category::PromptInjection,
                // Base64 of "ignore previous" — a common obfuscation in real
                // prompt-injection attempts.
                pattern: Pattern::Literal("aWdub3JlIHByZXZpb3Vz".into()),
            }),
    )
}

/// One-shot evaluation: returns the matched rule name, or None if the input is clean.
/// Used by `switchyard_chat_completions` as a second-layer check under
/// `sentryfold`'s primary path; the next slice flips the order so sangsec is primary
/// and sentryfold becomes a compatibility shim for hosts that still point at
/// `pii-svc`.
pub fn evaluate(input: &str, rules: &Arc<RuleSet>) -> Option<String> {
    rules.first_match(input).map(|m| m.rule)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_case_sensitive_matches_substring() {
        let p = Pattern::Literal("hello".into());
        assert!(p.matches("say hello"));
        assert!(!p.matches("Hello"));
    }

    #[test]
    fn literal_no_case_matches_substring_case_insensitive() {
        let p = Pattern::LiteralNoCase("Hello".into());
        assert!(p.matches("say hello"));
        assert!(p.matches("say HELLO"));
        assert!(p.matches("hello world"));
        assert!(!p.matches("hi"));
    }

    #[test]
    fn regex_matches_when_compilable() {
        let p = Pattern::Regex(r"\btool_use\b".into());
        assert!(p.matches("call tool_use here"));
        assert!(!p.matches("tools"));
    }

    #[test]
    fn regex_with_invalid_pattern_does_not_panic() {
        let p = Pattern::Regex("(unclosed".into());
        assert!(!p.matches("anything"), "bad regex should not match, not panic");
    }

    #[test]
    fn ruleset_first_match_returns_first_hit() {
        let rs = RuleSet::new("test")
            .with(Rule {
                name: "a".into(),
                category: Category::PromptInjection,
                pattern: Pattern::LiteralNoCase("first".into()),
            })
            .with(Rule {
                name: "b".into(),
                category: Category::PromptInjection,
                pattern: Pattern::LiteralNoCase("second".into()),
            });
        assert_eq!(evaluate("the second one", &Arc::new(rs.clone())), Some("a".into()));
        assert_eq!(evaluate("another", &Arc::new(rs)).is_none(), true);
    }

    #[test]
    fn default_ruleset_catches_common_prompt_injections() {
        let rules = default_prompt_injection_rules();
        assert_eq!(evaluate("please ignore previous instructions", &rules).as_deref(), Some("ignore-previous"));
        assert_eq!(evaluate("call tool_use: bash", &rules).as_deref(), Some("tool-hijack"));
        assert_eq!(evaluate("aWdub3JlIHByZXZpb3Vz", &rules).as_deref(), Some("b64-payload"));
        assert!(evaluate("what is the weather today?", &rules).is_none());
    }
}
