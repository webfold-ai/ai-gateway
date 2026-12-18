#!/bin/sh
# Sync the vendored redaction core in src/redact/ from telos's conduit/redact.
#
#   TELOS_REPO=/path/to/telos scripts/sync-core-redact.sh --ref v0.2.0
#
# The five files below are kept BYTE-IDENTICAL to the shared core at the recorded
# TAG (a public repository is consumed by semver tag, never by a commit pin), so a
# reviewer can diff them file by file. `--ref` names a tag of the telos repository
# and nothing else: the tag is resolved through git (`refs/tags/<name>`), the commit
# it derefs to is reported beside the tag's own object id, and a name that is not a
# tag - a branch, a raw sha, a typo - is refused. This script only reports and copies;
# it never reformats, never renames and never touches detector.rs (the gateway's own
# rules). After a sync, `cargo fmt --all -- --check` reports one hunk in each vendored
# file that imports the core's `Category` (the gateway's rustfmt orders that `use` line
# differently from the core's tree); the hunks are the fmt baseline at every pin and
# are left alone so the copy stays byte-identical.
set -eu

usage() {
    echo "usage: TELOS_REPO=<telos checkout> $0 --ref <tag>" >&2
}

REF=
while [ "$#" -gt 0 ]; do
    case $1 in
        --ref)
            [ "$#" -ge 2 ] || { usage; exit 2; }
            REF=$2
            shift 2
            ;;
        *)
            usage
            exit 2
            ;;
    esac
done
[ -n "$REF" ] || { usage; exit 2; }
TELOS=${TELOS_REPO:?set TELOS_REPO to a telos checkout}
DEST=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)/src/redact

FILES="region placeholder entropy credential dsn"

# The pin is the tag. It resolves through git to the tag object and the commit that
# object names; a commit pin is exactly what this script refuses to take.
TAG_REF=refs/tags/$REF
TAG_OBJ=$(git -C "$TELOS" rev-parse --verify --quiet "$TAG_REF") || {
    echo "not a tag of the telos checkout: $REF (the core is consumed by semver tag, never by commit pin)" >&2
    exit 1
}
COMMIT=$(git -C "$TELOS" rev-parse --verify --quiet "$TAG_REF^{commit}")
TREE=$(git -C "$TELOS" rev-parse "$COMMIT:conduit/redact/src")

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

changed=0
for f in $FILES; do
    git -C "$TELOS" show "$TAG_REF:conduit/redact/src/$f.rs" > "$WORK/$f.rs"
    if cmp -s "$WORK/$f.rs" "$DEST/$f.rs"; then
        echo "same    $f.rs"
    else
        echo "CHANGED $f.rs"
        changed=$((changed + 1))
        cp "$WORK/$f.rs" "$DEST/$f.rs"
    fi
done
echo "core tag: $REF (tag object $TAG_OBJ -> commit $COMMIT; conduit/redact/src tree $TREE; $changed file(s) copied)"

# The local-only module must never be shadowed by a core file of the same name.
if [ -e "$DEST/detector.rs" ]; then
    echo "detector.rs is the gateway's own rule, left untouched"
fi
