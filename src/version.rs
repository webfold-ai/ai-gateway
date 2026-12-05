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

/// `hub <version> commit <sha> (<short>)`, plus ` [uncommitted tree]` / ` [tree state unknown]`
/// when the tree was not known to be clean.
pub fn banner_for(version: &str, commit: &str, short: &str, tree: &str) -> String {
    let marker = match tree {
        "clean" => String::new(),
        "unknown" => " [tree state unknown]".to_string(),
        other => format!(" [{other}]"),
    };
    format!("hub {version} commit {commit} ({short}){marker}")
}

pub fn banner() -> String {
    banner_for(VERSION, COMMIT, COMMIT_SHORT, TREE)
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
        assert!(COMMIT == "unknown" || COMMIT.chars().all(|c| c.is_ascii_hexdigit()), "commit is hex or unknown");
        assert!(matches!(TREE, "clean" | "uncommitted tree" | "unknown"));
    }

    #[test]
    fn a_dirty_tree_is_marked_and_a_clean_one_is_not() {
        let sha = "1078c52fa9a8e7149b17e1f316d6db22b21d870f";
        assert_eq!(banner_for("0.10.1", sha, "1078c52fa9a8", "clean"), format!("hub 0.10.1 commit {sha} (1078c52fa9a8)"));
        assert!(banner_for("0.10.1", sha, "1078c52fa9a8", "uncommitted tree").ends_with("[uncommitted tree]"));
        assert!(banner_for("0.10.1", "unknown", "unknown", "unknown").contains("commit unknown"));
        assert!(banner_for("0.10.1", "unknown", "unknown", "unknown").ends_with("[tree state unknown]"));
    }
}
