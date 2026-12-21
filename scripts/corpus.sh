#!/bin/sh
# Copy Idyll's Cut corpus -- every program of its test corpora and tutorial
# that lowers, with what its reference interpreter says running it gives --
# into tests/corpus, where `cargo test` runs each on `glade`
# (crates/glade-cli/tests/corpus.rs).
#
#   scripts/corpus.sh [IDYLL_CHECKOUT]
#
# Without a checkout, Idyll's `master` is cloned into a temporary directory.

set -eu
here="$(cd "$(dirname "$0")/.." && pwd)"
idyll="${1:-}"
if [ -z "$idyll" ]; then
    idyll="$(mktemp -d)"
    trap 'rm -rf "$idyll"' EXIT
    git clone --depth 1 https://github.com/idyll-org/Idyll "$idyll" >/dev/null 2>&1
fi
[ -d "$idyll/cut-corpus" ] || { echo "error: $idyll has no cut-corpus/" >&2; exit 1; }
rm -rf "$here/tests/corpus"
mkdir -p "$here/tests"
cp -R "$idyll/cut-corpus" "$here/tests/corpus"
rm -rf "$here/tests/corpus/target" "$here/tests/corpus"/*/target
echo "copied $(ls "$here"/tests/corpus/*/*.cut | wc -l | tr -d ' ') programs from $idyll"
