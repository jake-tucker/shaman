#!/usr/bin/env bash
# Checks Shaman's pin of Rune with a copy of Rune's own check (`check_rune_pins.py`, copied unchanged from
# `scripts/check_rune_pins.py` at the pinned revision; copy it again when a bump changes it): every Rune line names one
# git URL and one revision, the workspace patches exactly the crates Rune patches at that revision, and `Cargo.lock`
# holds one Rune commit. Run from anywhere; it needs Python 3.11 or newer (`PYTHON` names another interpreter), and
# exits 3 without checking anything where it has none, so that `scripts/bump-rune.sh` can tell a check not run from one
# that failed.
#
# Rune's manifest at the pinned revision is read from Cargo's own checkout of it where a build has made one, and
# otherwise fetched from GitHub.
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
here=$(cd "$(dirname "$0")" && pwd)
python=${PYTHON:-python3}
if ! "$python" -c 'import sys; sys.exit(sys.version_info < (3, 11))' 2> /dev/null; then
    echo "Rune's pin check needs Python 3.11 or newer, and $python is older or missing." >&2
    echo "Name another with PYTHON=/path/to/python3.12." >&2
    exit 3
fi
rev=$(sed -n 's/^rune = { git = "https:\/\/github.com\/anomalyco\/rune", rev = "\([0-9a-f]*\)".*/\1/p' \
    "$root/crates/shaman-desktop/Cargo.toml")
if [ -z "$rev" ]; then
    echo "crates/shaman-desktop/Cargo.toml names no revision of Rune" >&2
    exit 1
fi

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
manifest="$scratch/rune-Cargo.toml"
checkout=$(ls -d "${CARGO_HOME:-$HOME/.cargo}"/git/checkouts/rune-*/"${rev:0:7}" 2> /dev/null | head -n 1 || true)
if [ -n "$checkout" ] && [ -f "$checkout/Cargo.toml" ]; then
    cp "$checkout/Cargo.toml" "$manifest"
else
    curl --fail --silent --show-error --location \
        "https://raw.githubusercontent.com/anomalyco/rune/$rev/Cargo.toml" --output "$manifest"
fi

cd "$root"
"$python" "$here/check_rune_pins.py" --rune-manifest "$manifest" --manifest Cargo.toml --lock Cargo.lock
