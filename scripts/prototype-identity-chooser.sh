#!/usr/bin/env bash
# PROTOTYPE, throwaway: runs this checkout's TUI with the step in which a machine first gets its identity standing in
# front of `/serve`, `/pair`, `/connect` and `/relay` (wayfinder ticket #1110, map #1105). Every probe result is made
# up. The TUI runs against a scratch Server on a channel and in directories of its own, so nothing of the real one is
# touched; the scratch Server is stopped as the TUI leaves.
#
#   scripts/prototype-identity-chooser.sh                 # the TUI; then /serve, /pair, /connect or /relay
#   scripts/prototype-identity-chooser.sh b windows 5s    # open on a variant (a|b|c), a machine, a probe time
#   scripts/prototype-identity-chooser.sh --no-terminal   # what a command with no one at its screen would say
#
# Machines: mac, mac-old, windows, tpm-65, linux-denied, no-tpm. Probe times: 0.2s, 1.5s, 5s, 15s.
# In the TUI: F2/F3 variant, F4 machine, F5 probe time, F6 forget the identity so the step is asked again.
# A first run opens onboarding over the Landing; Esc leaves it.

set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
scratch=${SHAMAN_SCRATCH_ROOT:-${TMPDIR:-/tmp}/shaman-prototype-identity-chooser}
shaman="$root/target/debug/shaman"

scratch_shaman() {
  SHAMAN_STATE_DIR="$scratch/state" SHAMAN_DATA_DIR="$scratch/data" SHAMAN_CONFIG_DIR="$scratch/config" \
    SHAMAN_CHANNEL="prototype-identity-chooser" SHAMAN_IDENTITY_STORE=file "$shaman" "$@"
}

# From the checkout, so cargo reads its pinned toolchain and configuration wherever this is run from.
echo "Building Shaman" >&2
(cd "$root" && cargo build --locked --bin shaman)

if [ "${1:-}" = --no-terminal ]; then
  SHAMAN_PROTOTYPE_NO_TERMINAL=1 "$shaman"
  exit 0
fi

mkdir -p "$scratch/state" "$scratch/data" "$scratch/config"
# A port of its own, so serving does not collide with the real Server's, and no reclaiming of Worktrees: to a Server
# on scratch data, every Worktree the real one manages is an orphan. The prototype's build reclaims nothing either.
printf '{\n  "serving": { "port": %s },\n  "worktree": { "autoReclaim": "off" }\n}\n' "${SHAMAN_SCRATCH_PORT:-7793}" \
  > "$scratch/config/shaman.jsonc"
# A Server left by an earlier build would not answer this one.
scratch_shaman server stop > /dev/null 2>&1 || true
trap 'scratch_shaman server stop > /dev/null 2>&1 || true' EXIT

SHAMAN_PROTOTYPE_VARIANT="${1:-a}" SHAMAN_PROTOTYPE_MACHINE="${2:-mac}" SHAMAN_PROTOTYPE_PROBE="${3:-1.5s}" \
  scratch_shaman
