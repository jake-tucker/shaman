#!/usr/bin/env bash
# Checks that a macOS build of shaman links only what every Mac it runs on already carries, so it runs from anywhere,
# as a bare executable or inside Shaman.app, with no entitlement, no provisioning profile and nothing bundled beside it
# (ADR-0097): every dylib it links is under /usr/lib or /System/Library, it has no LC_RPATH to look anywhere else
# from, and the macOS it names as its minimum is exactly the oldest Shaman runs on.
#
#   scripts/check-macos-linkage.sh target/aarch64-apple-darwin/release/shaman [minimum macOS]
#
# The minimum defaults to MINIMUM_MACOS in crates/shaman-macos-enclave/build.rs, which the Secure Enclave bridge is
# built for, and Rust's aarch64-apple-darwin target sets for the binary; keep the two in step.
set -euo pipefail

binary=${1:?usage: $0 <binary> [minimum macOS]}
minimum=${2:-$(sed -nE 's/^const MINIMUM_MACOS: \(u32, u32\) = \(([0-9]+), ([0-9]+)\);$/\1.\2/p' \
  "$(dirname "$0")/../crates/shaman-macos-enclave/build.rs")}
if [ -z "$minimum" ]; then
  echo "::error::MINIMUM_MACOS could not be read from crates/shaman-macos-enclave/build.rs."
  exit 1
fi
failed=0

# The first line names the binary; each after it, one dylib it links.
dylibs=$(otool -L "$binary" | tail -n +2 | sed -E 's/^[[:space:]]+(.*) \(compatibility version .*$/\1/')
while IFS= read -r dylib; do
  case "$dylib" in
    /usr/lib/* | /System/Library/*) ;;
    *)
      echo "::error::$binary links $dylib, which is not part of macOS."
      failed=1
      ;;
  esac
done <<< "$dylibs"

commands=$(otool -l "$binary")
rpaths=$(grep -c '^ *cmd LC_RPATH$' <<< "$commands" || true)
if [ "$rpaths" != 0 ]; then
  echo "::error::$binary has $rpaths LC_RPATH entries, where it should have none:"
  grep -A2 '^ *cmd LC_RPATH$' <<< "$commands"
  failed=1
fi

minos=$(awk '$1 == "cmd" { build = ($2 == "LC_BUILD_VERSION") } build && $1 == "minos" { print $2; exit }' \
  <<< "$commands")
if [ "$minos" != "$minimum" ]; then
  echo "::error::$binary asks for macOS ${minos:-(none named)}, where it should ask for $minimum."
  failed=1
fi

if [ "$failed" = 0 ]; then
  echo "$binary links only macOS's own libraries, has no LC_RPATH, and runs on macOS $minimum and later:"
  echo "$dylibs"
fi
exit "$failed"
