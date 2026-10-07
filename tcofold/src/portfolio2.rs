//! portfolio — duplicate-exposure caps (INTENT-2026-08-30 L).
//!
//! The system must never recommend five similar servers. This face caps candidate buys per
//! component family and per chassis class, so exposure is explicit — you buy at most `cap`
//! R740-family entries, at most `cap` converted-desktop entries, etc.

/// Exposure cap check for a set of candidate families/chassis.
#[derive(Debug, Clone, Default)]
pub struct Exposure {
    /// per family or per chassis-class cap (the user's "five similar servers" guard)
    pub cap_per_family: usize,
    pub cap_per_class: usize,
}

impl Exposure {
    /// How many of `family` already in the candidate set?
    pub fn family_count(&self, candidates: &[&str], family: &str) -> usize {
        candidates.iter().filter(|c| **c == family).count()
    }

    /// True when adding one more of `family` exceeds the per-family cap.
    pub fn blocked(&self, candidates: &[&str], family: &str) -> bool {
        self.family_count(candidates, family) >= self.cap_per_family
    }

    /// The candidate's class (chassis category) — used to cap similar-shape exposure.
    pub fn class_of(family: &str) -> &'static str {
        let f = family.to_ascii_lowercase();
        if f.contains("r740") || f.contains("r750") || f.contains("dl380") || f.contains("x99") {
            "enterprise-rack"
        } else if f.contains("mini") || f.contains("ms-0") || f.contains("nuc") || f.contains("sff")
        {
            "mini-sff"
        } else if f.contains("optiplex")
            || f.contains("elitedesk")
            || f.contains("thinkcentre")
            || f.contains("precision")
        {
            "converted-desktop"
        } else if f.contains("connectx") || f.contains("82599") || f.contains("x710") {
            "nic"
        } else {
            "other"
        }
    }

    /// Per-class count of the candidates (type erasure: recompute from the class label).
    pub fn class_count(candidates: &[&str], cls: &str) -> usize {
        candidates
            .iter()
            .filter(|c| Self::class_of(c) == cls)
            .count()
    }
}

/// Filter a candidate list down to the ones the caps allow (returns NOT-blocked in order).
pub fn within_caps<'a>(candidates: &[&'a str], caps: &Exposure) -> Vec<&'a str> {
    let mut accepted = Vec::new();
    for c in candidates {
        // per-class cap
        let cls = Exposure::class_of(c);
        if Exposure::class_count(&accepted, cls) >= caps.cap_per_class {
            continue;
        }
        // per-family cap
        if accepted.iter().filter(|a| **a == *c).count() >= caps.cap_per_family {
            continue;
        }
        accepted.push(*c);
    }
    accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_similar_servers_capped() {
        let caps = Exposure {
            cap_per_family: 2,
            cap_per_class: 2,
        };
        let cands = ["R740-A", "R740-B", "R740-C", "R740-D", "R740-E"]; // five same family
        let kept = within_caps(&cands, &caps);
        assert_eq!(kept.len(), 2, "only 2 of five R740s should survive");
        assert_eq!(kept[0], "R740-A");
        assert_eq!(kept[1], "R740-B");
    }

    #[test]
    fn class_spread_allowed() {
        let caps = Exposure {
            cap_per_family: 2,
            cap_per_class: 1,
        };
        // one per class; R740-A and X99-B are the SAME class so only the first passes
        let cands = ["R740-A", "X99-B", "MS-01-C", "Optiplex-D", "ConnectX-3-E"];
        let kept = within_caps(&cands, &caps);
        assert_eq!(
            kept.len(),
            4,
            "one per distinct class (enterprise-rack / mini-sff / desktop / nic)"
        );
        assert_eq!(kept[0], "R740-A");
        assert!(
            !kept.contains(&"X99-B"),
            "X99-B shares enterprise-rack with R740-A and must be capped"
        );
        assert!(kept.contains(&"MS-01-C"));
    }

    #[test]
    fn family_count_matches() {
        let e = Exposure {
            cap_per_family: 2,
            cap_per_class: 3,
        };
        assert_eq!(e.family_count(&["R740", "R740", "R750"], "R740"), 2);
        assert!(e.blocked(&["R740", "R740"], "R740"));
    }
}
