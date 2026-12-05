//! What this binary was built from, stamped by `build.rs`. `hub --version` prints [`banner`].
//!
//! Nothing here is served over HTTP: `/health` stays an unauthenticated "Working!" and does not
//! report a version or a commit.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The full source commit, or `unknown`. Never empty.
pub const COMMIT: &str = env!("HUB_GIT_SHA");
pub const COMMIT_SHORT: &str = env!("HUB_GIT_SHORT");
/// `clean`, `uncommitted tree`, or `unknown` (no git and no build argument said).
pub const TREE: &str = env!("HUB_GIT_TREE");
/// The cargo profile: `release` or `debug` (or `unknown`).
pub const PROFILE: &str = env!("HUB_PROFILE");
/// The profile's opt-level: `0`, `1`, `2`, `3`, `s`, `z` (or `unknown`).
pub const OPT_LEVEL: &str = env!("HUB_OPT_LEVEL");

/// `hub <version> commit <sha> (<short>) profile <profile> opt-level <n>`, plus ` [uncommitted tree]` /
/// ` [tree state unknown]` when the tree was not known to be clean. The stack's `accept-image.sh` parses this
/// line: keep the words `commit`, `profile` and `opt-level` and the bracketed markers as they are.
pub fn banner_for(version: &str, commit: &str, short: &str, profile: &str, opt_level: &str, tree: &str) -> String {
    let marker = match tree {
        "clean" => String::new(),
        "unknown" => " [tree state unknown]".to_string(),
        other => format!(" [{other}]"),
    };
    format!("hub {version} commit {commit} ({short}) profile {profile} opt-level {opt_level}{marker}")
}

pub fn banner() -> String {
    banner_for(VERSION, COMMIT, COMMIT_SHORT, PROFILE, OPT_LEVEL, TREE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stamp_is_never_empty() {
        assert!(!VERSION.is_empty());
        assert!(!COMMIT.is_empty());
        assert!(!COMMIT_SHORT.is_empty());
        assert!(!TREE.is_empty());
        assert!(!PROFILE.is_empty());
        assert!(!OPT_LEVEL.is_empty());
        assert!(COMMIT == "unknown" || COMMIT.chars().all(|c| c.is_ascii_hexdigit()), "commit is hex or unknown");
        assert!(matches!(TREE, "clean" | "uncommitted tree" | "unknown"));
        assert!(matches!(PROFILE, "release" | "debug" | "unknown"));
    }

    #[test]
    fn the_test_build_reports_the_profile_it_was_built_with() {
        // `cargo test` builds the dev profile: the stamp must say so (a release build says `release`)
        assert_eq!(PROFILE, if cfg!(debug_assertions) { "debug" } else { "release" });
    }

    #[test]
    fn a_dirty_tree_is_marked_and_a_clean_one_is_not() {
        let sha = "1078c52fa9a8e7149b17e1f316d6db22b21d870f";
        assert_eq!(
            banner_for("0.10.1", sha, "1078c52fa9a8", "release", "3", "clean"),
            format!("hub 0.10.1 commit {sha} (1078c52fa9a8) profile release opt-level 3")
        );
        assert!(banner_for("0.10.1", sha, "1078c52fa9a8", "release", "3", "uncommitted tree").ends_with("[uncommitted tree]"));
        assert!(banner_for("0.10.1", "unknown", "unknown", "release", "3", "unknown").contains("commit unknown"));
        assert!(banner_for("0.10.1", "unknown", "unknown", "release", "3", "unknown").ends_with("[tree state unknown]"));
        assert!(banner_for("0.10.1", sha, "1078c52fa9a8", "debug", "0", "clean").contains("profile debug opt-level 0"));
    }
}
