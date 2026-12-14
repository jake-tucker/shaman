#!/usr/bin/env bash
# Disposable-channel and installed-build validation helper for post-quantum
# identities and pairing (Issue #1147, Spec #1130, Decisions #1124, #1127, #1129).
#
# Never touches a developer's everyday Shaman channel, pairings, relays, or
# hardware keys. All physical release validation results are recorded separately
# from virtual/CI/rehearsal evidence in docs/validation/0987-hardware-identity.md.

set -euo pipefail

usage() {
  cat >&2 <<'EOF'
Usage: scripts/pq-physical-validation.sh <command> [args...]

Commands:
  channel [prefix]        Print a fresh disposable SHAMAN_CHANNEL export and
                          teardown commands for installed-build testing.
  qr-fixtures [--report]  Launch the synthetic Compact QR scan fixture harness
                          (fixtures 1-3 + capacity overflow; zero real secrets).
  apple-probe [args...]   Run the macOS Secure Enclave capability probe
                          (P-256, ML-DSA-87, ML-DSA-65).
  apple-65 [args...]      Run the dedicated macOS Secure Enclave ML-DSA-65
                          end-to-end harness (pass --keychain on physical Mac).
  apple-both [args...]    Run the macOS Secure Enclave harness for both 65 & 87.
  workloads [args...]     Run the PQ workload & 64/256 stress benchmark harness
                          (default: --workload all --reps 100).
EOF
  exit 2
}

if [ $# -lt 1 ]; then
  usage
fi

cmd=$1
shift

case "$cmd" in
  channel)
    prefix=${1:-pq-val}
    if [[ ! "$prefix" =~ ^[A-Za-z0-9._-]+$ ]]; then
      echo "Invalid channel prefix '$prefix': use only letters, digits, '.', '_' or '-'." >&2
      exit 2
    fi
    stamp=$(date -u +%Y%m%dT%H%M%SZ)
    channel="${prefix}-${stamp}-$$"
    quoted_channel=$(printf '%q' "$channel")
    cat <<EOF
# Disposable channel for installed-build post-quantum validation (#1147).
# Run these lines in your shell before exercising an installed release binary:
export SHAMAN_CHANNEL=${quoted_channel}
unset SHAMAN_IDENTITY_STORE

# When finished with this disposable channel, tear it down cleanly:
#   shaman server stop || true
#   shaman server identity reset --yes || true
#   unset SHAMAN_CHANNEL SHAMAN_IDENTITY_STORE
EOF
    ;;

  qr-fixtures)
    exec cargo run --locked -p shaman-tui --example invite_qr_fixtures -- "$@"
    ;;

  apple-probe)
    exec cargo run --locked --example pq_apple_harness -- --mode probe "$@"
    ;;

  apple-65)
    exec cargo run --locked --example pq_apple_harness -- --mode 65 "$@"
    ;;

  apple-both)
    exec cargo run --locked --example pq_apple_harness -- --mode both "$@"
    ;;

  workloads)
    if [ $# -eq 0 ]; then
      exec cargo run --release --locked --example pq_workload_harness -- --workload all --reps 100
    else
      exec cargo run --release --locked --example pq_workload_harness -- "$@"
    fi
    ;;

  -h | --help | help)
    usage
    ;;

  *)
    echo "Unknown command: $cmd" >&2
    usage
    ;;
esac
