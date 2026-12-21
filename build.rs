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

mod tenant_cutoff;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn is_sha(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn main() {
    println!("cargo:rerun-if-changed=tenant-callers.tsv");
    tenant_cutoff::check(env!("CARGO_PKG_VERSION"), tenant_cutoff::INVENTORY)
        .expect("tenant caller release gate");
    println!("cargo:rerun-if-env-changed=HUB_GIT_SHA");
    println!("cargo:rerun-if-env-changed=HUB_GIT_DIRTY");
    // Re-evaluate the stamp on EVERY build. Watching only .git/HEAD and .git/index left a stale "clean" stamp behind when a tracked
    // file was edited afterwards (the dirty marker never appeared). A path that does not exist is always considered changed, so cargo
    // runs this script each time. THE COST, stated plainly: every `cargo build`, `cargo test` and `cargo check` in this source tree then
    // recompiles hub_lib and the binary even when nothing changed (cargo rebuilds the package whenever its build script re-runs; the
    // dependencies are not rebuilt). Docker and CI builds start from a fresh tree anyway.
    println!("cargo:rerun-if-changed=.hub-stamp-always-rerun");

    let from_env = std::env::var("HUB_GIT_SHA")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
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
    let sha = if is_sha(&sha) {
        sha.to_ascii_lowercase()
    } else {
        "unknown".to_string()
    };
    let short: String = if sha == "unknown" {
        "unknown".to_string()
    } else {
        sha.chars().take(12).collect()
    };
    // The cargo profile this binary is built with: `release` or `debug`, and its opt-level. The stack refuses to accept
    // an image whose binary is not `profile release` (the deployed hub was once an unoptimised debug build).
    let profile = std::env::var("PROFILE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let opt = std::env::var("OPT_LEVEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=HUB_PROFILE={profile}");
    println!("cargo:rustc-env=HUB_OPT_LEVEL={opt}");
    println!("cargo:rustc-env=HUB_GIT_SHA={sha}");
    println!("cargo:rustc-env=HUB_GIT_SHORT={short}");
    println!("cargo:rustc-env=HUB_GIT_TREE={tree}");
}
