#!/usr/bin/env bash
# Runs the tests with their temporary files on a RAM disk, which on macOS takes the full suite from about 174s to
# 132s. Each test keeps its Server's state, SQLite databases and Git repositories under TMPDIR, and on the system
# volume parallel tests queue on its flushes to disk while Spotlight indexes what they write. A RAM disk makes the
# flushes nearly free and is never indexed. Elsewhere the tests run with the usual temporary directory.
#
#   scripts/test-on-ramdisk.sh [<cargo nextest run arguments>...]
#   scripts/test-on-ramdisk.sh --detach
#
# The disk is made on first use and reused until --detach or a reboot. It holds as much of the Mac's memory as has
# been written to it, up to its size, until it is detached.
#
# A run of the whole suite waits for a slot for heavy work (scripts/heavy.sh), which every checkout shares. One narrowed
# to a crate or to named targets does not; a filter alone still builds every test binary, so it does.
#
# Environment:
#   SHAMAN_TEST_RAMDISK_MB  The disk's size when it is made. Defaults to 2048.
#
# Kept to what macOS's bash 3.2 runs.

set -euo pipefail

VOLUME=/Volumes/shaman-test-ram

# Enough descriptors for the Relay tests, which open more than macOS's default 256.
ulimit -n 4096 2> /dev/null || true

heavy="$(cd "$(dirname "$0")" && pwd)/heavy.sh"

if [ "${1:-}" = --detach ]; then
  if [ "$(uname -s)" = Darwin ] && [ -d "$VOLUME" ]; then
    diskutil eject "$VOLUME" > /dev/null
  fi
  exit 0
fi

# Skip linking examples by default. Adding --tests to an explicit --test or --lib would expand a focused build.
default_targets=true
for arg in "$@"; do
  case "${arg%%=*}" in
    --) break ;;
    --lib|--bin|--bins|--example|--examples|--test|--tests|--bench|--benches|--all-targets|--archive-file|--binaries-metadata)
      default_targets=false
      break ;;
  esac
done
if [ "$default_targets" = true ]; then
  set -- --tests "$@"
fi

focused=false
for arg in "$@"; do
  case "$arg" in
    --) break ;;
    -p*|--package|--package=*|--lib|--bin|--bin=*|--example|--example=*|--test|--test=*|--bench|--bench=*)
      focused=true
      break ;;
  esac
done

if [ "$(uname -s)" = Darwin ]; then
  if [ ! -d "$VOLUME" ]; then
    size_mb=${SHAMAN_TEST_RAMDISK_MB:-2048}
    device=$(hdiutil attach -nomount "ram://$((size_mb * 2048))" 2> /dev/null | awk '{ print $1 }')
    diskutil erasevolume APFS "$(basename "$VOLUME")" "$device" > /dev/null
  fi
  mkdir -p "$VOLUME/tmp"
  export TMPDIR="$VOLUME/tmp/"
fi

if [ "$focused" = true ]; then
  exec cargo nextest run "$@"
fi
exec "$heavy" cargo nextest run "$@"
