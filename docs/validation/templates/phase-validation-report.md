# Phase <N> Validation Report: <Phase Title>

> **Release sign-off status (physical hardware): NOT YET PERFORMED.**
>
> Automated CI checks, loopback rehearsals, and closed implementation issues never grant release approval.
> Physical installed-build observations across real devices and explicit maintainer ratification are required before shipping.
>
> Spec: [Spec #1168](https://github.com/jake-tucker/shaman/issues/1168) · Verification matrix: [Decision #1164](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110) · Phase issue: `#<ISSUE_NUMBER>`

---

## 1. Publication privacy checklist

Confirm every item before committing this report:

- [ ] Public source revision(s) and toolchain versions only.
- [ ] Anonymous environment categories only (for example `macOS arm64`, `Linux x86_64`, `Windows 11 arm64`, `iPhone (iOS 27.x)`).
- [ ] All commands use placeholders (`<OLD_BIN>`, `<CURRENT_BIN>`, `<CHANNEL>`, `<TARGET>`, `<BASELINE_JSON>`, `<CANDIDATE_JSON>`).
- [ ] Synthetic fixtures only (RFC 5737 `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`, `.example`/`.example.com`, dummy pins/tokens).
- [ ] Excluded: real names, hostnames, private/public IPs, stable device identifiers, real 64-hex fingerprints, credentials, tokens, secrets, personal paths, and private payloads.
- [ ] Raw traces/captures kept private outside this repository.
- [ ] Checked with `cargo run --locked --example release_baselines -- check-public-safe <REPORT_PATH>`.

---

## 2. Build and environment metadata

| Field | Value |
| --- | --- |
| Phase | `phase-<N>` |
| Candidate git revision | `<COMMIT_SHA>` |
| Pinned floor git revision | `<FLOOR_COMMIT_SHA>` (protocol floor `<FLOOR>`) |
| Preceding floor git revision (if cutover) | `<PRECEDING_COMMIT_SHA or none>` |
| Rust toolchain | `<TOOLCHAIN>` |
| Relay protocol | `<unstable-2 or unstable-3>` |
| Anonymous environment categories | `<e.g. macOS arm64; Linux x86_64; Windows x86_64; physical iPhone>` |
| Recorded date (UTC) | `<YYYY-MM-DD>` |

---

## 3. Reproducible commands (placeholders)

```sh
# 1. Schema and pinned floor manifest guard
cargo run --locked -p shaman-pairing-wire -- check
cargo run --locked -p shaman-pairing-wire -- check-floor

# 2. Build pinned floor binary and run bidirectional cross-release harness
cargo build --locked --package shaman --bin shaman --example pairing_floor_harness
./target/debug/examples/pairing_floor_harness build-floor --slot current --out <FLOOR_BIN>
./target/debug/examples/pairing_floor_harness run \
  --old-bin <FLOOR_BIN> \
  --current-bin ./target/debug/shaman \
  --manifest crates/shaman-pairing-wire/pairing-floor.json
# Add `--preceding-bin <PRECEDING_BIN>` when validating a floor cutover.

# 3. Release size capture and like-for-like comparison
cargo run --locked --example release_baselines -- size-measure \
  --phase phase-<N> --target <TARGET> --profile dist [--include-ios] \
  --out <CANDIDATE_SIZE_JSON>
cargo run --locked --example release_baselines -- size-compare \
  <BASELINE_SIZE_JSON> <CANDIDATE_SIZE_JSON> --fail-on-budget

# 4. Relay load rehearsal and comparison
cargo run --release --locked --example release_baselines -- relay-load \
  --phase phase-<N> --joins <JOINS> --serving-machines <SERVING_MACHINES> \
  --iterations <ITERATIONS> --payload-mib-per-iteration <PAYLOAD_MIB_PER_ITERATION> \
  --out <CANDIDATE_LOAD_JSON>
cargo run --locked --example release_baselines -- load-compare \
  <BASELINE_LOAD_JSON> <CANDIDATE_LOAD_JSON> --fail-on-budget
```

---

## 4. Cross-release pairing compatibility matrix

| Direction | Enrolment | Unknown-way skip / refusal | Health | Live updates | Listing | Live SSE session | Approval intervention | Follow-up prompt | Result |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `old-peer -> current-server` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` |
| `current-peer -> old-server` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` | `<pass/fail>` |

### Cutover refusal and trust-preserving healing (when `preceding_floor` applies)

| Direction | Refusal status | `Peer.behind` noted | Update guidance free of "version"/"floor" | Original identities & grants preserved | Healed after upgrade without second ceremony | Result |
| --- | --- | --- | --- | --- | --- | --- |
| `preceding-peer -> current-server` | `<Ahead / n/a>` | `<yes / n/a>` | `<yes / n/a>` | `<yes / n/a>` | `<yes / n/a>` | `<pass / n/a>` |
| `current-peer -> preceding-server` | `<Behind / n/a>` | `<n/a>` | `<yes / n/a>` | `<yes / n/a>` | `<yes / n/a>` | `<pass / n/a>` |

---

## 5. Automated scenarios, reliability counts, and distributions

Target: 100 consecutive passes per ordinary automated scenario, 20 per principal physical handoff, and 10,000 seeded simulations before general availability (retain failing seeds privately).

| Scenario | Scope (`automated` / `loopback` / `physical`) | Runs | Failures | p50 (ms) | p95 (ms) | p99 (ms) | Worst (ms) | Budget | Status |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `<scenario name>` | `<scope>` | `<N>` | `<0>` | `<x>` | `<x>` | `<x>` | `<x>` | `<budget>` | `<pass/fail/not yet performed>` |

---

## 6. Release size comparison (like-for-like, separate per artifact)

Paste output of `release_baselines size-compare` (both incremental phase delta and cumulative delta from `pre-phase-1`):

| Artifact | Pre-Phase 1 Baseline | Candidate | Cumulative delta | Growth target | Status |
| --- | ---: | ---: | ---: | ---: | --- |
| `shaman` (stripped, `dist`) | `<bytes / MiB>` | `<bytes / MiB>` | `<delta>` | `+5.0 MiB` | `<within budget / OVER BUDGET>` |
| `shaman-relay` (stripped, `dist`) | `<bytes / MiB>` | `<bytes / MiB>` | `<delta>` | `+2.0 MiB` | `<within budget / OVER BUDGET>` |
| `libshaman_thin_client.a` (iOS Rust archive, `size`) | `<bytes / MiB>` | `<bytes / MiB>` | `<delta>` | `+5.0 MiB` | `<within budget / OVER BUDGET>` |
| `Shaman.app/Shaman` (linked iOS executable, `Release`) | `<bytes / MiB>` | `<bytes / MiB>` | `<delta>` | `+3.0 MiB` | `<within budget / OVER BUDGET>` |

Duplicate dependency audit (`cargo tree --duplicates`): `<count and notes>`.

---

## 7. Relay load, resource costs, and iPhone standby energy

| Metric | Baseline | Candidate | Delta | Target | Scope |
| --- | ---: | ---: | ---: | --- | --- |
| Active joins / configured caps | `<N / 8192 / 256>` | `<N / 8192 / 256>` | — | `8,192 conns, 256 joins/account` | `<loopback / Linux scale>` |
| Byte throughput (MiB/s) | `<x>` | `<x>` | `<% delta>` | `<= 10% regression` | `<scope>` |
| Memory per active join (KiB/join) | `<x>` | `<x>` | `<% delta>` | `<= +20%` | `<scope>` |
| Packet throughput & CPU (Phase 3+) | `<n/a>` | `<n/a>` | `<n/a>` | `<independent>` | `<scope>` |
| Relay verifications (ok / shed) vs endpoint signatures | `<r_ok/r_shed vs e_sig>` | `<r_ok/r_shed vs e_sig>` | — | `<separated>` | `<scope>` |
| iPhone 1 h settled-viewing standby (Wi-Fi / cellular) | `<n/a>` | `<n/a>` | `<n/a>` | `<= 5% extra energy, <= 100 KiB/h, 0 in background/Low Data Mode` | `physical iPhone` |

---

## 8. Failures, limitations, and maintainer decision

- **Failures observed**: `<none or summary with anonymous seeds/categories>`
- **Limitations / unrun environments**: `<explicitly list unavailable or deferred physical checks>`
- **Maintainer ratification**: `NOT YET RATIFIED` (update only after physical evidence review)
