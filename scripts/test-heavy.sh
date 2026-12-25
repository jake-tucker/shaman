#!/usr/bin/env bash
# Tests scripts/heavy.sh on macOS and Linux, with locks of its own, so that it neither waits for real work nor holds it
# up, and that scripts/test-on-ramdisk.sh and scripts/ios-test.sh take a slot where they should.
#
#   scripts/test-heavy.sh

set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
HEAVY="$ROOT/scripts/heavy.sh"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
export SHAMAN_HEAVY_DIR="$WORK/locks"
unset SHAMAN_HEAVY_SLOT SHAMAN_HEAVY_SLOTS

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

# Waits up to ten seconds for a command to succeed.
until_true() {
  local tries
  for tries in {1..100}; do
    if "$@" 2> /dev/null; then return; fi
    sleep 0.1
  done
  fail "never came true: $*"
}
exists() { [ -e "$1" ]; }
says() { grep -q "$2" "$1"; }
gone() { ! kill -0 "$1"; }

# Starts a command that holds a slot until it is killed, and leaves its process as `held`.
hold() {
  rm -f "$WORK/started"
  "$HEAVY" sh -c ': > "$1"; exec sleep 60' - "$WORK/started" &
  held=$!
  until_true exists "$WORK/started"
}
# Kills it, and reaps it quietly.
end() {
  kill "-$1" "$held"
  wait "$held" 2> /dev/null || true
}

echo "== exit status, output and arguments are the command's"
status=0
"$HEAVY" sh -c 'exit 7' || status=$?
[ "$status" = 7 ] || fail "exit status $status, not 7"
status=0
"$HEAVY" "$WORK/nothing-here" 2> /dev/null || status=$?
[ "$status" = 127 ] || fail "exit status $status of a command that is not there, not 127"
[ "$("$HEAVY" printf '%s|' 'a b' '' '*' 2> /dev/null)" = 'a b||*|' ] || fail "arguments changed"

echo "== a signal reaches the command, whose own end is reported"
"$HEAVY" sh -c 'trap "exit 9" TERM; : > "$1"; while :; do sleep 0.1; done' - "$WORK/trapping" 2> /dev/null &
held=$!
until_true exists "$WORK/trapping"
kill -TERM "$held"
status=0
wait "$held" || status=$?
[ "$status" = 9 ] || fail "exit status $status after TERM, not 9"

echo "== a second command waits, says for whom, and runs once the first ends"
hold 2> /dev/null
"$HEAVY" sh -c ': > "$1"' - "$WORK/second" 2> "$WORK/said" &
second=$!
until_true says "$WORK/said" "held by process $held since"
sleep 1.5
[ ! -e "$WORK/second" ] || fail "ran beside the first"

echo "== kill -9 of the holder lets the slot go"
end KILL
until_true exists "$WORK/second"
wait "$second"

echo "== kill -9 of one that waits holds up nobody"
hold 2> /dev/null
"$HEAVY" true 2> "$WORK/said" &
waiting=$!
until_true says "$WORK/said" Waiting
"$HEAVY" sh -c ': > "$1"' - "$WORK/third" 2> "$WORK/said-third" &
third=$!
until_true says "$WORK/said-third" Waiting
kill -KILL "$waiting"
wait "$waiting" 2> /dev/null || true
end TERM
until_true exists "$WORK/third"
wait "$third"

echo "== many at once never run together, and all run"
mkdir "$WORK/ran"
runs=()
for n in 1 2 3 4 5 6; do
  "$HEAVY" sh -c 'mkdir "$1/alone" || exit 1; sleep 0.2; rmdir "$1/alone"; : > "$1/ran/$2"' - \
    "$WORK" "$n" 2> /dev/null &
  runs+=($!)
done
for run in "${runs[@]}"; do wait "$run" || fail "two ran at once"; done
[ "$(find "$WORK/ran" -type f | wc -l)" -eq 6 ] || fail "not all ran"

echo "== within a slot another is taken at once, and outside it a stale one is not believed"
"$HEAVY" "$HEAVY" sh -c "'$HEAVY' --held && '$HEAVY' true" 2> /dev/null || fail "not re-entrant"
if "$HEAVY" --held; then fail "held where nothing is"; fi
stale=$("$HEAVY" sh -c 'echo "$SHAMAN_HEAVY_SLOT"' 2> /dev/null)
hold 2> /dev/null
if SHAMAN_HEAVY_SLOT=$stale "$HEAVY" --held; then fail "believed a slot that another holds since"; fi
end TERM

echo "== a daemon left behind holds no slot, nor keeps the output open"
daemon=$("$HEAVY" sh -c 'sleep 60 > /dev/null 2>&1 & echo $!' 2> /dev/null)
"$HEAVY" true 2> /dev/null &
until_true gone $!
kill "$daemon" || fail "the daemon did not outlive its command"

echo "== two slots let two run, and none lets any"
hold 2> /dev/null
SHAMAN_HEAVY_SLOTS=2 "$HEAVY" true 2> "$WORK/said"
[ ! -s "$WORK/said" ] || fail "waited for the second slot"
SHAMAN_HEAVY_SLOTS=0 "$HEAVY" "$HEAVY" true 2> "$WORK/said"
[ ! -s "$WORK/said" ] || fail "waited where there are no slots"
end TERM

echo "== it runs the command where it cannot keep a lock"
: > "$WORK/file"
[ "$(SHAMAN_HEAVY_DIR="$WORK/file" "$HEAVY" "$HEAVY" echo ran 2> /dev/null)" = ran ] || fail "did not run"

echo "== the test scripts take a slot for a whole run and not for a focused one"
mkdir "$WORK/bin"
# Stands in for cargo, and says whether it runs in a slot.
cat > "$WORK/bin/cargo" << STUB
#!/bin/sh
if '$HEAVY' --held; then echo held; else echo free; fi
STUB
chmod +x "$WORK/bin/cargo"
# Not macOS, so that no RAM disk is made.
printf '#!/bin/sh\necho Linux\n' > "$WORK/bin/uname"
chmod +x "$WORK/bin/uname"
suite() { PATH="$WORK/bin:$PATH" "$ROOT/scripts/test-on-ramdisk.sh" "$@" 2> /dev/null; }
[ "$(suite)" = held ] || fail "the whole suite took no slot"
[ "$(suite -E 'test(x)')" = held ] || fail "a filter alone took no slot"
[ "$(suite --test tui_local)" = free ] || fail "one target took a slot"
[ "$(suite -p shaman-tui)" = free ] || fail "one crate took a slot"

# In a checkout of its own, whose simulators are only names.
mkdir -p "$WORK/checkout/scripts" "$WORK/checkout/ios/ShamanUI"
cp "$ROOT/scripts/ios-test.sh" "$HEAVY" "$WORK/checkout/scripts/"
printf '#!/bin/sh\necho udid\n' > "$WORK/checkout/scripts/ios-simulator.sh"
printf '#!/bin/sh\nshift 2\nexec "$@"\n' > "$WORK/checkout/scripts/ios-pose.sh"
printf '#!/bin/sh\nif "%s" --held; then echo held; else echo free; fi >> "%s"\nexit 1\n' "$HEAVY" "$WORK/ios" \
  > "$WORK/bin/xcodebuild"
chmod +x "$WORK/checkout/scripts/"* "$WORK/bin/xcodebuild"
ios() {
  rm -f "$WORK/ios"
  # Two clones, whatever number suits this machine.
  SHAMAN_IOS_CLONES=2 PATH="$WORK/bin:$PATH" "$WORK/checkout/scripts/ios-test.sh" "$@" > /dev/null 2>&1 || true
  sort -u "$WORK/ios"
}
[ "$(ios all)" = held ] || fail "the whole run took no slot"
[ "$(ios posed open)" = held ] || fail "a posed run took no slot"
[ "$(ios duo -only-testing:ShamanUITests/A -only-testing:ShamanUITests/B)" = held ] || fail "clones took no slot"
[ "$(ios duo -only-testing:ShamanUITests/A)" = free ] || fail "one class took a slot"
[ "$(ios pro -only-testing ShamanUIUnitTests)" = free ] || fail "the package's tests took a slot"

echo "All passed."
