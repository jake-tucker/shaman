#!/usr/bin/env bash
# Lists the build output that idle checkouts leave on the disk, and the simulators of checkouts that are gone, and
# deletes them only when told to. Cargo never clears any of it, and a worktree's comes to tens of gigabytes.
#
#   scripts/reclaim-build-output.sh             # says what would go, and what is left and why
#   scripts/reclaim-build-output.sh --delete    # deletes it
#
#   --incremental-after <days>   How long a worktree is idle before its incremental compilation state goes, which
#                                costs it one slower build of the workspace's own crates. Defaults to 1. A checkout
#                                pulled every day is never idle for one: 0 reaches it, and spares only what is
#                                changing now.
#   --whole-after <days>         How long before all Cargo built there goes, which costs it a whole build, and how long
#                                a simulator goes unused. Defaults to 3.
#
# The worktrees are those `git worktree list` names, the main checkout among them. One is left alone whole where any
# file of it, its index or its build output changed within those days, where a Cargo lock of its target directory is
# held, or where it is locked (`git worktree lock`). Cargo's locks are held while its output is deleted, so a build
# begun meanwhile waits.
#
# In a target directory only what Cargo names is deleted: the entries of `deps`, `build`, `examples`, `incremental` and
# `.fingerprint`, under `debug`, `release`, `dist`, `size` or a target triple's, whose names end in Cargo's hash. All
# else is left, as people keep notes, evidence and packages there, and so are the finished executables beside those
# directories. `cargo clean` deletes the lot.
#
# A simulator goes where scripts/ios-simulator.sh could have made it, by its name and its device, no worktree has the
# directory its name gives, it is shut down, and it was not used within the days of --whole-after. A clone of its own,
# which `git worktree list` does not name, is not known here; its simulator is made again when next asked for.
#
# For macOS and Linux, and kept to what macOS's bash 3.2 runs.

set -euo pipefail

usage() {
  echo "usage: $0 [--delete] [--incremental-after <days>] [--whole-after <days>]" >&2
  exit 2
}

delete=false
incremental_after=1
whole_after=3
while [ $# -gt 0 ]; do
  case "$1" in
    --delete) delete=true ;;
    --incremental-after | --whole-after)
      case "${2:-}" in '' | *[!0-9]*) usage ;; esac
      if [ "$1" = --whole-after ]; then whole_after=$2; else incremental_after=$2; fi
      shift
      ;;
    *) usage ;;
  esac
  shift
done

root=$(cd "$(dirname "$0")/.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
# The size in KiB of each thing listed, a line each.
sizes="$scratch/sizes"
: > "$sizes"

# How Cargo ends the names it gives: 16 hexadecimal digits, and 13 letters and digits for incremental state.
hex='[0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
hashed="*-$hex$hex$hex$hex*"
any='[0-9a-z]'
incremental="*-$any$any$any$any$any$any$any$any$any$any$any$any$any"

human() {
  awk -v kib="$1" 'BEGIN {
    if (kib >= 1048576) printf "%.1f GiB", kib / 1048576; else printf "%.0f MiB", kib / 1024 }'
}

# Whether anything of a worktree changed within so many days: a file of it, but for the worktrees within it, what Git
# keeps of it, or what was built there, as far down as every build changes something.
used_within() {
  local tree=$1 days=$2 git
  local recent=(-mmin "-$((days * 1440))")
  git=$(git -C "$tree" rev-parse --absolute-git-dir)
  [ -n "$(
    {
      find "$tree" -mindepth 1 \( -name .git -o -name .worktrees -o -path "$tree/target" \) -prune -o \
        -type f "${recent[@]}" -print
      find "$git/HEAD" "$git/index" "$git/logs/HEAD" "${recent[@]}" -print
      find "$tree/target" -maxdepth 4 "${recent[@]}" -print
    } 2> /dev/null | head -n 1
  )" ]
}

# Cargo's output directories in a target directory. None is reached through a symbolic link.
outputs_of() {
  local target=$1 at profile
  [ -d "$target" ] && [ ! -L "$target" ] || return 0
  for at in "$target" "$target"/{aarch64,armv7,i686,x86_64}-*; do
    [ -d "$at" ] && [ ! -L "$at" ] || continue
    for profile in debug release dist size; do
      if [ -d "$at/$profile/.fingerprint" ] && [ ! -L "$at/$profile" ]; then echo "$at/$profile"; fi
    done
  done
}

# Takes every Cargo lock of a target directory without waiting, and holds them until this shell ends. Fails where
# another holds one, or where there is no telling.
lock_target() {
  local lock fd=20
  while IFS= read -r lock; do
    eval "exec $fd< \"\$lock\""
    perl -e 'use Fcntl ":flock"; open(my $lock, "<&=", shift) or exit 1; flock($lock, LOCK_EX | LOCK_NB) or exit 1' \
      "$fd" || return 1
    fd=$((fd + 1))
  done < <(find "$1" -maxdepth 3 -type f \
    \( -name .cargo-lock -o -name .cargo-build-lock -o -name .cargo-artifact-lock \))
}

# Finds what goes of an output directory, `incremental` or `whole`, and does to it what `find` is told. What Cargo knows
# its output by goes first, so that one stopped halfway is built again and not believed.
in_output() {
  local output=$1 what=$2 directory
  shift 2
  if [ "$what" = whole ]; then
    for directory in .fingerprint deps build examples; do
      [ -d "$output/$directory" ] && [ ! -L "$output/$directory" ] || continue
      find "$output/$directory" -mindepth 1 -maxdepth 1 -name "$hashed" "$@"
    done
  fi
  if [ -d "$output/incremental" ] && [ ! -L "$output/incremental" ]; then
    find "$output/incremental" -mindepth 1 -maxdepth 1 -name "$incremental" "$@"
  fi
}

# Lists what goes of a worktree, and deletes it if told to. Run in a shell of its own, as that holds Cargo's locks.
reclaim() {
  local tree=$1 locked=$2 what output size
  if [ -z "$(outputs_of "$tree/target")" ]; then return; fi
  echo "$tree"
  if $locked; then
    echo "  left: the worktree is locked"
    return
  fi
  if used_within "$tree" "$incremental_after"; then
    echo "  left: used within $incremental_after day(s)"
    return
  fi
  what=whole
  if used_within "$tree" "$whole_after"; then what=incremental; fi
  # Let go at once where nothing is deleted, or a build would wait while this measures.
  if ! (lock_target "$tree/target"); then
    echo "  left: Cargo is at work there"
    return
  fi
  if $delete && ! lock_target "$tree/target"; then
    echo "  left: Cargo is at work there"
    return
  fi
  while IFS= read -r output; do
    size=$(in_output "$output" "$what" -exec du -sk {} + | awk '{ sum += $1 } END { print sum + 0 }')
    [ "$size" -gt 0 ] || continue
    echo "  $(human "$size"): $what output in ${output#"$tree/"}"
    if $delete; then in_output "$output" "$what" -exec rm -rf {} +; fi
    echo "$size" >> "$sizes"
  done < <(outputs_of "$tree/target")
}

trees=()
tree=
locked=false
# Every record ends in an empty line, and its first names the worktree.
while IFS= read -r line; do
  case "$line" in
    "worktree "*)
      tree=${line#worktree }
      locked=false
      ;;
    locked | "locked "*) locked=true ;;
    "")
      if [ -n "$tree" ] && [ -d "$tree" ]; then
        trees+=("$tree")
        (reclaim "$tree" "$locked")
      fi
      tree=
      ;;
  esac
done < <(git -C "$root" worktree list --porcelain; echo)

# The state of a simulator now, as one may have been booted since they were listed.
state_of() {
  xcrun simctl list devices -j | jq -r --arg udid "$1" '.devices[][] | select(.udid == $udid) | .state'
}

if [ "$(uname -s)" = Darwin ] && command -v xcrun > /dev/null && command -v jq > /dev/null &&
  xcrun simctl list devices -j > "$scratch/devices" 2> /dev/null; then
  for tree in "${trees[@]}"; do basename "$tree"; done > "$scratch/checkouts"
  # The names and devices of scripts/ios-simulator.sh. A name is taken for a checkout's whichever way it can be read.
  jq -r --rawfile checkouts "$scratch/checkouts" --argjson days "$whole_after" '
    ($checkouts | split("\n")) as $there
    | .devices[][]
    | select(.name | startswith("Shaman "))
    | (.name | ltrimstr("Shaman ")) as $whole
    | (.deviceTypeIdentifier | ltrimstr("com.apple.CoreSimulator.SimDeviceType.")) as $device
    | (if $device == "iPhone-18-Pro" then $whole
       elif $device == "iPhone-Duo" and ($whole | endswith(" duo")) then $whole | rtrimstr(" duo")
       elif $device == "iPhone-18-Pro-Max" and ($whole | endswith(" pro-max")) then $whole | rtrimstr(" pro-max")
       else empty end) as $checkout
    | select(any($there[]; . == $checkout or . == $whole) | not)
    | (if .state != "Shutdown" then "it is \(.state | ascii_downcase)"
       elif .lastUsedAt and (now - (.lastUsedAt | fromdateiso8601)) < $days * 86400
       then "used within \($days) day(s)" else "" end) as $left
    | [.udid, ((.dataPathSize // 0) / 1024 | floor), .name, $left] | join("\u001f")' \
    "$scratch/devices" > "$scratch/orphans"
  while IFS=$'\x1f' read -r udid size name left; do
    echo "Simulator \"$name\" ($udid), of no worktree here"
    if [ -z "$left" ] && $delete; then
      if [ "$(state_of "$udid")" != Shutdown ]; then
        left="it was booted meanwhile"
      elif ! xcrun simctl delete "$udid"; then
        left="simctl did not delete it"
      fi
    fi
    if [ -n "$left" ]; then
      echo "  left: $left"
      continue
    fi
    echo "  $(human "$size")"
    echo "$size" >> "$sizes"
  done < "$scratch/orphans"
fi

total=$(human "$(awk '{ sum += $1 } END { print sum + 0 }' "$sizes")")
if $delete; then
  echo "Deleted about $total."
else
  echo "About $total would go. Nothing was deleted: --delete does so."
fi
