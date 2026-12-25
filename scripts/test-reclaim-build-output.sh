#!/usr/bin/env bash
# Tests scripts/reclaim-build-output.sh on a repository and simulators made up for it. Nothing outside a temporary
# directory is listed or deleted: `xcrun` is a stand-in.
#
#   scripts/test-reclaim-build-output.sh

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
# As Git resolves it, which macOS's own temporary directory is not.
WORK=$(cd "$(mktemp -d)" && pwd -P)
holding=
cleanup() {
  if [ -n "$holding" ]; then
    kill "$holding" 2> /dev/null || true
    wait "$holding" 2> /dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() {
  echo "FAILED: $*" >&2
  if [ -f "$WORK/said" ]; then cat "$WORK/said" >&2; fi
  exit 1
}
there() { local path; for path in "$@"; do [ -e "$path" ] || fail "gone: $path"; done; }
gone() { local path; for path in "$@"; do [ ! -e "$path" ] || fail "still there: $path"; done; }
says() { grep -qF -- "$1" "$WORK/said" || fail "does not say: $1"; }

main="$WORK/a checkout"
git init -q "$main"
mkdir "$main/scripts"
cp "$ROOT/scripts/reclaim-build-output.sh" "$main/scripts/"
echo /target > "$main/.gitignore"
git -C "$main" add .
git -C "$main" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -qm test
hash=0123456789abcdef

# Fills an output directory as Cargo does.
output() {
  local at=$1
  mkdir -p "$at"/{deps,build/a-$hash,.fingerprint/a-$hash,examples,incremental/a-0123456789xyz/s-1}
  : > "$at/.cargo-lock"
  : > "$at/.cargo-build-lock"
  head -c 2000000 /dev/zero > "$at/deps/liba-$hash.rlib"
  head -c 2000000 /dev/zero > "$at/incremental/a-0123456789xyz/s-1/state"
  : > "$at/deps/a-$hash.d"
  : > "$at/examples/a-$hash"
  : > "$at/shaman"
}
# What Cargo makes of it, less what it is told to rebuild from.
all_of() { echo "$1/deps/liba-$hash.rlib" "$1/build/a-$hash" "$1/.fingerprint/a-$hash" "$1/examples/a-$hash"; }

for name in idle resting edited locked building linked; do
  tree="$WORK/$name"
  git -C "$main" worktree add -q "$tree" -b "$name"
  output "$tree/target/debug"
done
idle="$WORK/idle/target"
output "$idle/dist"
output "$idle/aarch64-apple-ios/size"
# What people keep there, some of it named like Cargo's.
output "$idle/evidence-$hash/debug"
echo notes > "$idle/notes.md"
echo notes > "$idle/dist/notes.md"
echo notes > "$idle/debug/deps/notes.md"
mkdir "$idle/debug/incremental/kept" "$idle/dist/pkg"
git -C "$main" worktree lock "$WORK/locked"
mv "$WORK/linked/target" "$WORK/elsewhere"
ln -s "$WORK/elsewhere" "$WORK/linked/target"

find "$WORK" -exec touch -h -t 202001010000 {} +
# Used two days ago, and just now.
two_days_ago=$(perl -MPOSIX -e 'print strftime("%Y%m%d%H%M", localtime(time - 2 * 86400))')
touch -t "$two_days_ago" "$WORK/resting/target/debug/deps"
touch "$WORK/edited/.gitignore"

# The simulators, and an xcrun that lists them and writes down what it deletes.
simulator() {
  printf '{"udid":"%s","name":"%s","state":"%s","lastUsedAt":"%s","dataPathSize":1073741824,' "$1" "$2" "$4" "$5"
  printf '"deviceTypeIdentifier":"com.apple.CoreSimulator.SimDeviceType.%s"}' "$3"
}
old=2020-01-01T00:00:00Z
{
  printf '{"devices":{"iOS":['
  simulator ORPHAN "Shaman gone" iPhone-18-Pro Shutdown $old; echo ,
  simulator ORPHAN-DUO "Shaman gone duo" iPhone-Duo Shutdown $old; echo ,
  simulator ORPHAN-MAX "Shaman gone pro-max" iPhone-18-Pro-Max Shutdown $old; echo ,
  simulator BOOTED "Shaman left" iPhone-18-Pro Booted $old; echo ,
  simulator RECENT "Shaman recent" iPhone-18-Pro Shutdown "$(date -u +%Y-%m-%dT%H:%M:%SZ)"; echo ,
  simulator LIVE "Shaman idle" iPhone-18-Pro Shutdown $old; echo ,
  simulator LIVE-DUO "Shaman a checkout duo" iPhone-Duo Shutdown $old; echo ,
  simulator OTHER-DEVICE "Shaman demo" iPhone-17 Shutdown $old; echo ,
  simulator OTHERS "iPhone 18 Pro" iPhone-18-Pro Shutdown $old
  printf ']}}\n'
} > "$WORK/devices.json"
mkdir "$WORK/bin"
cat > "$WORK/bin/xcrun" << STUB
#!/bin/sh
case "\$2" in
  list) cat '$WORK/devices.json' ;;
  delete) echo "\$3" >> '$WORK/deleted' ;;
esac
STUB
printf '#!/bin/sh\necho Darwin\n' > "$WORK/bin/uname"
chmod +x "$WORK/bin/"*

# Holds a lock as Cargo does.
perl -e 'use Fcntl ":flock"; open(my $f, "<", shift); flock($f, LOCK_EX); open(my $s, ">", shift); close $s; sleep 60' \
  "$WORK/building/target/debug/.cargo-build-lock" "$WORK/held" &
holding=$!
until [ -e "$WORK/held" ]; do sleep 0.1; done

run() { PATH="$WORK/bin:$PATH" "$main/scripts/reclaim-build-output.sh" "$@" > "$WORK/said" 2>&1 || fail "run $*"; }

echo "== it lists, and deletes nothing"
before=$(find "$WORK/idle" "$WORK/resting" | sort)
run
says "whole output in target/debug"
says "whole output in target/dist"
says "whole output in target/aarch64-apple-ios/size"
says "incremental output in target/debug"
says "Nothing was deleted"
[ "$before" = "$(find "$WORK/idle" "$WORK/resting" | sort)" ] || fail "something changed"
[ ! -e "$WORK/deleted" ] || fail "deleted a simulator"

echo "== told to, it deletes what Cargo made in an idle worktree, and nothing else there"
run --delete
says "Deleted about"
for at in debug dist aarch64-apple-ios/size; do
  # shellcheck disable=SC2046 # No path has a space.
  gone $(all_of "$idle/$at") "$idle/$at/incremental/a-0123456789xyz"
  there "$idle/$at/shaman" "$idle/$at/.cargo-lock"
done
there "$idle/notes.md" "$idle/dist/notes.md" "$idle/dist/pkg" "$idle/debug/deps/notes.md" \
  "$idle/debug/incremental/kept" "$idle/evidence-$hash/debug/deps/liba-$hash.rlib"

echo "== a worktree used two days ago loses its incremental state alone"
# shellcheck disable=SC2046
there $(all_of "$WORK/resting/target/debug")
gone "$WORK/resting/target/debug/incremental/a-0123456789xyz"

echo "== one edited, locked, being built or linked elsewhere is left whole"
says "left: used within 1 day(s)"
says "left: the worktree is locked"
says "left: Cargo is at work there"
for at in "$WORK/"{edited,locked,building}/target/debug "$WORK/elsewhere/debug"; do
  # shellcheck disable=SC2046
  there $(all_of "$at") "$at/incremental/a-0123456789xyz"
done

echo "== only simulators of no worktree go, shut down and unused"
[ "$(sort "$WORK/deleted" | tr '\n' ' ')" = "ORPHAN ORPHAN-DUO ORPHAN-MAX " ] || fail "deleted $(cat "$WORK/deleted")"
says "left: it is booted"
says "left: used within 3 day(s)"

echo "== Cargo's own lock is seen"
if command -v cargo > /dev/null; then
  crate="$WORK/edited"
  mkdir "$crate/src"
  printf '[package]\nname = "a"\nversion = "0.1.0"\nedition = "2024"\n[workspace]\n' > "$crate/Cargo.toml"
  printf 'fn main() {}\n' > "$crate/src/main.rs"
  # Says that it began, and then takes its time.
  cat > "$crate/build.rs" << 'RUST'
fn main() {
    std::fs::write("began", "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(8));
}
RUST
  (cd "$crate" && RUSTC_WRAPPER='' CARGO_TARGET_DIR="$crate/target" cargo build -q --offline) &
  building=$!
  for _ in {1..300}; do if [ -e "$crate/began" ]; then break; fi; sleep 0.1; done
  there "$crate/began"
  # Aged, so that the lock alone spares it.
  find "$crate" "$main/.git/worktrees/edited" -exec touch -t 202001010000 {} +
  run --delete
  [ "$(grep -A1 -xF "$crate" "$WORK/said" | tail -n 1)" = "  left: Cargo is at work there" ] || fail "missed the lock"
  wait "$building" || fail "the build failed"
else
  echo "   skipped: there is no cargo"
fi

echo "All passed."
