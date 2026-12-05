//! Stamps the source commit into the binary, so `hub --version` names what it was built from.
//!
//! Sources, in order:
//!   1. the build argument / environment `HUB_GIT_SHA` (a Docker build context has no `.git`, so the
//!      Dockerfile passes `--build-arg HUB_GIT_SHA=<sha>`; `HUB_GIT_DIRTY=1|0` says whether that tree
//!      was dirty, and is `unknown` when absent),
//!   2. `git rev-parse HEAD` and `git status --porcelain` in the source tree,
//!   3. neither: the commit is the text `unknown`. The stamp is never empty.
//!
//! A dirty tree is reported as `uncommitted tree`, never as the bare commit.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn is_sha(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn main() {
    println!("cargo:rerun-if-env-changed=HUB_GIT_SHA");
    println!("cargo:rerun-if-env-changed=HUB_GIT_DIRTY");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/index");

    let from_env = std::env::var("HUB_GIT_SHA").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let (sha, tree) = if let Some(sha) = from_env {
        let tree = match std::env::var("HUB_GIT_DIRTY").as_deref() {
            Ok("1") => "uncommitted tree",
            Ok("0") => "clean",
            _ => "unknown",
        };
        (sha, tree)
    } else if let Some(sha) = git(&["rev-parse", "HEAD"]) {
        let tree = match git(&["status", "--porcelain"]).map(|s| s.is_empty()) {
            Some(true) => "clean",
            Some(false) => "uncommitted tree",
            None => "unknown",
        };
        (sha, tree)
    } else {
        ("unknown".to_string(), "unknown")
    };
    let sha = if is_sha(&sha) { sha.to_ascii_lowercase() } else { "unknown".to_string() };
    let short: String = if sha == "unknown" { "unknown".to_string() } else { sha.chars().take(12).collect() };
    println!("cargo:rustc-env=HUB_GIT_SHA={sha}");
    println!("cargo:rustc-env=HUB_GIT_SHORT={short}");
    println!("cargo:rustc-env=HUB_GIT_TREE={tree}");
}
