#!/usr/bin/env bash
# Check that the vendored hooks copy has not drifted from its recorded digest.
#
# src/hooks.SHA256SUMS records the digest of webfold-ai/telos v0.2.0
# conduit/src/hooks.rs and the digest of the copy at src/hooks.rs. This script
# recomputes the copy's digest and fails on a mismatch. When TELOS_HOOKS_RS
# points at a telos checkout's conduit/src/hooks.rs, the upstream digest is
# checked as well.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
sums="$root/src/hooks.SHA256SUMS"
copy="$root/src/hooks.rs"

fail() {
    echo "hooks provenance: $*" >&2
    exit 1
}

[ -f "$sums" ] || fail "missing $sums"
[ -f "$copy" ] || fail "missing $copy"

recorded_upstream=$(awk '$2 == "upstream/conduit/src/hooks.rs" { print $1 }' "$sums")
recorded_copy=$(awk '$2 == "src/hooks.rs" { print $1 }' "$sums")
[ -n "$recorded_upstream" ] || fail "no upstream digest recorded"
[ -n "$recorded_copy" ] || fail "no copy digest recorded"

grep -q 'webfold-ai/telos' "$sums" || fail "the source repository is not named"
grep -q 'v0\.2\.0' "$sums" || fail "the source tag is not named"
grep -q 'conduit/src/hooks.rs' "$sums" || fail "the source path is not named"

actual_copy=$(sha256sum "$copy" | awk '{ print $1 }')
if [ "$actual_copy" != "$recorded_copy" ]; then
    fail "src/hooks.rs is $actual_copy, recorded $recorded_copy (drift)"
fi

if [ -n "${TELOS_HOOKS_RS:-}" ]; then
    [ -f "$TELOS_HOOKS_RS" ] || fail "TELOS_HOOKS_RS is not a file: $TELOS_HOOKS_RS"
    actual_upstream=$(sha256sum "$TELOS_HOOKS_RS" | awk '{ print $1 }')
    if [ "$actual_upstream" != "$recorded_upstream" ]; then
        fail "telos v0.2.0 conduit/src/hooks.rs is $actual_upstream, recorded $recorded_upstream"
    fi
fi

echo "hooks provenance ok: copy $actual_copy; upstream telos v0.2.0 $recorded_upstream"
