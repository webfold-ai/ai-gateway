#!/usr/bin/env bash
# The gateway's own CI gates (ci.yml), run in this order, with the numbers kept.
set -u
WORK="${BOXRUN_WORK:-.box}"
mkdir -p "$WORK"
cargo fmt --check > "$WORK/fmt.log" 2>&1; echo "fmt_exit=$?"
bash scripts/check-hooks-provenance.sh > "$WORK/hooks-provenance.log" 2>&1; echo "hooks_provenance_exit=$?"
cargo clippy -- -D warnings > "$WORK/clippy.log" 2>&1; echo "clippy_exit=$?"
cargo build --verbose > "$WORK/build.log" 2>&1; echo "build_exit=$?"
cargo test --verbose > "$WORK/test.log" 2>&1; echo "test_exit=$?"
