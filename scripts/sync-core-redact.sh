#!/bin/sh
# Sync the vendored redaction core in src/redact/ from telos's conduit/redact.
#
#   TELOS_REPO=/path/to/telos scripts/sync-core-redact.sh <telos-sha>
#
# The five files below are kept BYTE-IDENTICAL to the shared core at the recorded
# sha, so a reviewer can diff them file by file. This script only reports and
# copies; it never reformats, never renames and never touches detector.rs (the
# gateway's own rules). Run `cargo fmt --check` afterwards and expect it to pass
# on these files: the core is already formatted.
set -eu

SHA=${1:?usage: TELOS_REPO=<telos checkout> $0 <telos-sha>}
TELOS=${TELOS_REPO:?set TELOS_REPO to a telos checkout}
DEST=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)/src/redact

FILES="region placeholder entropy credential dsn"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

changed=0
for f in $FILES; do
    git -C "$TELOS" show "$SHA:conduit/redact/src/$f.rs" > "$WORK/$f.rs"
    if cmp -s "$WORK/$f.rs" "$DEST/$f.rs"; then
        echo "same    $f.rs"
    else
        echo "CHANGED $f.rs"
        changed=$((changed + 1))
        cp "$WORK/$f.rs" "$DEST/$f.rs"
    fi
done
echo "core sha: $SHA ($changed file(s) copied)"

# The local-only module must never be shadowed by a core file of the same name.
if [ -e "$DEST/detector.rs" ]; then
    echo "detector.rs is the gateway's own rule, left untouched"
fi
