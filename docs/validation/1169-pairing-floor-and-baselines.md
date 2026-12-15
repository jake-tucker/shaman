# Issue #1169: Real Pairing Floor Harness and Pre-Phase 1 Release Baselines

> **Release sign-off status (physical hardware): NOT YET PERFORMED.**
>
> Loopback rehearsals, automated CI checks, and pre-change baselines never substitute for physical installed-build validation across real Macs, Linux/Windows machines, iPhones, or Linux-scale relay topologies (Spec [#1168](https://github.com/jake-tucker/shaman/issues/1168), Decision [#1164](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110)).

Recorded for [issue #1169](https://github.com/jake-tucker/shaman/issues/1169) (Phase 1 · Addressing and LAN discovery · ADR-0078, ADRs 0115–0120). The live Pairing wire remains at floor `147` (`PROTOCOL_VERSION = 147`, `PROTOCOL_FLOOR = 147`) until the coordinated Layer 1 cutover (#1177).

---

## 1. Pinned floor-147 release build (`pairing-floor.json`)

Committed at `crates/shaman-pairing-wire/pairing-floor.json` alongside `crates/shaman-pairing-wire/pairing-wire.json` and validated by `cargo run --locked -p shaman-pairing-wire -- check-floor` on every PR in `.github/workflows/build.yml`.

| Field | Pinned value |
| --- | --- |
| `protocol_floor` | `147` |
| `protocol_version` | `147` |
| `package_version` | `0.5.15` |
| `revision` | `33d0338ef66215d7b90d179646e6ec5d3c789571` |
| `toolchain` | `1.99.1` |
| `cargo_lock_sha256` | `7a7877c526dfaaf66f181f2fda3e081213d29064d764dbdcb6c2714b6e170b4d` |
| `build_command` | `cargo build --locked --profile release --package shaman --bin shaman` |
| `preceding_floor` | `null` (populated automatically via `rebind-floor` at cutover #1177) |

### Reproducible floor build and bidirectional harness commands

```sh
# 1. Validate schema and pinned floor manifest
cargo run --locked -p shaman-pairing-wire -- check
cargo run --locked -p shaman-pairing-wire -- check-floor

# 2. Build the harness and current executable
cargo build --locked --package shaman --bin shaman --example pairing_floor_harness

# 3. Build the pinned 147 floor binary reproducibly from git history
#    (verifies Cargo.lock SHA-256, rust-toolchain.toml, --locked build, and __build-info)
./target/debug/examples/pairing_floor_harness build-floor \
  --slot current \
  --manifest crates/shaman-pairing-wire/pairing-floor.json \
  --out <FLOOR_BIN> \
  --target-dir <FLOOR_TARGET_DIR>

# 4. Run real-binary bidirectional checks (disposable channels, matching local clients)
./target/debug/examples/pairing_floor_harness run \
  --old-bin <FLOOR_BIN> \
  --current-bin ./target/debug/shaman \
  --manifest crates/shaman-pairing-wire/pairing-floor.json

# 5. At a deliberate floor cutover PR (such as #1177), rebind with `--pending-cutover`
#    (retaining the old floor in `preceding_floor` while the cutover PR's final
#    merge SHA does not exist yet):
cargo run --locked -p shaman-pairing-wire -- rebind-floor \
  --protocol-floor <NEW_FLOOR> \
  --protocol-version <NEW_VERSION> \
  --package-version <NEW_PKG_VERSION> \
  --pending-cutover \
  --toolchain <TOOLCHAIN> \
  --cargo-lock-sha256 <NEW_LOCK_SHA256>

#    Once the cutover commit lands on `main`, replace `"HEAD"` with its exact
#    40-character commit SHA:
cargo run --locked -p shaman-pairing-wire -- pin-floor \
  --revision <MERGED_COMMIT_SHA> \
  --cargo-lock-sha256 <MERGED_LOCK_SHA256>

#    Build both slots and pass `--preceding-bin <PRECEDING_BIN>` to `run`
#    to exercise bidirectional refusal and trust-preserving healing without a second ceremony.
```

---

## 2. Pre-Phase 1 release size baseline (`aarch64-apple-darwin` + `aarch64-apple-ios`)

Machine-readable baseline snapshot: `docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json`
Baseline revision: `33d0338ef66215d7b90d179646e6ec5d3c789571` (`v0.5.15`, Rust `1.99.1`)
Environment category: `macOS aarch64` · Recorded date (UTC): `2026-12-15`

All four release artifacts are measured separately using like-for-like release build configurations:

| Artifact | Build configuration | Baseline bytes | Baseline (MiB) | Spec #1168 cumulative growth target |
| --- | --- | ---: | ---: | ---: |
| `shaman` (stripped) | `cargo build --profile dist --locked --target aarch64-apple-darwin --package shaman --bin shaman` | `66,881,024` | `63.783` | `+5.0 MiB` |
| `shaman-relay` (stripped) | `cargo build --profile dist --locked --target aarch64-apple-darwin --package shaman-relay` | `7,834,416` | `7.471` | `+2.0 MiB` |
| `libshaman_thin_client.a` (iOS Rust archive) | `scripts/build-ios-core.sh device` (`aarch64-apple-ios`, `--profile size`) | `21,272,216` | `20.287` | `+5.0 MiB` |
| `Shaman.app/Shaman` (linked iOS executable) | `xcodebuild -project ios/Shaman.xcodeproj -scheme Shaman -configuration Release -destination 'generic/platform=iOS' CODE_SIGNING_ALLOWED=NO` | `23,646,288` | `22.551` | `+3.0 MiB` |

Duplicate dependency audit (`cargo tree --locked --duplicates`): **43** duplicate crate families across the workspace (recorded in `docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json` so subsequent phases can track and reduce crate duplication).

### Reproducible size capture and comparison command

```sh
# Measure a candidate build like-for-like
cargo run --locked --example release_baselines -- size-measure \
  --phase <PHASE_LABEL> \
  --target <TARGET_TRIPLE> \
  --profile dist \
  --include-ios \
  --out <CANDIDATE_SIZE_JSON>

# Compare against the committed pre-Phase 1 baseline (enforcing Spec #1168 growth targets)
cargo run --locked --example release_baselines -- size-compare \
  docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json \
  <CANDIDATE_SIZE_JSON> \
  --fail-on-budget
```

---

## 3. Pre-Phase 1 `unstable-2` relay load baseline (loopback rehearsal)

Machine-readable baseline snapshot: `docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json`
Scope: `loopback-rehearsal` on `macOS aarch64` (single process hosting the in-process `RunningRelay`, 4 serving endpoints, and 256 peer endpoints under 1 account with synthetic `SoftwareMlDsa87` identities; rehearsal baseline only, not Linux-scale or physical-network sign-off). The `shaman-relay` crate code measured here matches `v0.5.15`/`v0.5.16` with no relay code changes.

| Metric | Pre-Phase 1 value | Notes / Spec #1168 target |
| --- | ---: | --- |
| Relay protocol & caps | `unstable-2` (`8,192` conns / `256` joins per account) | Production defaults (`CONNECTIONS_AT_ONCE`, `JOINED_CONNECTIONS_PER_ACCOUNT`) |
| Simultaneous active byte joins | `256` across `4` serving machines (`0` failures) | Full per-account cap (`256 joins/account`), opened in waves of `64` (`16`/server), held open together |
| Sustained repeated payload | `5` iterations × `128.0 MiB` (`640.0 MiB` total bidirectional) | `134,217,728 B`/iteration (`671,088,640 B` total) client -> relay -> server -> relay -> client over PQ mTLS 1.3 |
| Sustained byte throughput (median; min–max) | `1,758.95 MiB/s` (`1,533.23`–`1,768.13 MiB/s`) | Median across 5 repeated iterations; target `<= 10%` regression against like-for-like baseline |
| Join latency (p50 / p95 / p99 / worst) | `42.393 / 47.775 / 49.093 / 49.228 ms` | End-to-end relay join + PQ mTLS 1.3 handshake across all 256 joins |
| RSS delta (`before -> active`) | `17,039,360 B -> 206,110,720 B` (`+189,071,360 B`) | `738,560 B/join` (`721.2 KiB/join`, combined relay + endpoints); target `<= +20%` |
| Process peak RSS | `254,296,064 B` (`242.52 MiB`) | `ru_maxrss` high-water mark |
| CPU (`user / system`) & peak FDs | `1,881.16 ms / 1,540.54 ms` · `1,053` FDs | Measured separately via `getrusage` / `/dev/fd` |
| Relay verifications vs endpoint signatures | `521` ok (`0` shed) vs `1,033` endpoint signatures | Tracked independently |

### Reproducible relay load capture and comparison command

The CLI defaults (`--joins 256 --serving-machines 4 --iterations 5 --payload-mib-per-iteration 64`) match the committed baseline verbatim; `load-compare --fail-on-budget` rejects missing memory measurements or any workload/environment mismatch.

```sh
# Capture a candidate rehearsal snapshot in --release mode (defaults match baseline)
cargo run --release --locked --example release_baselines -- relay-load \
  --phase <PHASE_LABEL> \
  --out <CANDIDATE_LOAD_JSON>

# Compare against the pre-Phase 1 baseline (<= +20% memory/join, <= 10% throughput regression)
cargo run --locked --example release_baselines -- load-compare \
  docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json \
  <CANDIDATE_LOAD_JSON> \
  --fail-on-budget
```

---

## 4. Public-safe template and synthetic fixtures

- **Public-safe phase validation report template**: `docs/validation/templates/phase-validation-report.md`
- **Synthetic zero-secret floor-147 fixtures**: `docs/validation/fixtures/synthetic-floor-147.json`
- **Public-safety scanner**: `cargo run --locked --example release_baselines -- check-public-safe <FILE>...` (also enforced automatically in `crates/shaman-pairing-wire/tests/floor_compatibility.rs`).

---

## 5. Recorded verification results (`macOS aarch64`, Rust `1.99.1`)

All checks below were executed on the branch build (`v0.5.16`, protocol `147`/floor `147`) against the real pinned floor-147 build (`v0.5.15`, rev `33d0338ef662`, protocol `147`/floor `147`):

| Check | Command | Recorded outcome |
| --- | --- | --- |
| Wire schema & floor manifest | `cargo run --locked -p shaman-pairing-wire -- check && cargo run --locked -p shaman-pairing-wire -- check-floor` | **PASS** — wire `147 -> 147`, floor `147 -> 147`, no shape change; manifest verified against `v0.5.15` (`33d0338ef662`). |
| Real-binary floor build (`build-floor`) | `pairing_floor_harness build-floor --slot current --manifest crates/shaman-pairing-wire/pairing-floor.json --out <FLOOR_BIN>` | **PASS** — git-blob `Cargo.lock` SHA-256 and `rust-toolchain.toml` (`1.99.1`) verified, `--locked` release build succeeded, `__build-info` confirmed `v0.5.15` (`147`/`147`). |
| Real-binary bidirectional harness (`run`) | `pairing_floor_harness run --old-bin <FLOOR_BIN> --current-bin ./target/debug/shaman --manifest crates/shaman-pairing-wire/pairing-floor.json` | **PASS** — `old-peer -> current-server` (`748 ms`) and `current-peer -> old-server` (`689 ms`) passed enrolment, unknown-way skip/refusal, health, live updates, listing, live SSE session, approval intervention, and follow-up prompt via each binary's own matching CLI and disposable channels. |
| Pairing-wire & baseline unit/integration tests | `cargo nextest run --locked --tests -p shaman-pairing-wire` | **PASS** — `47/47` tests passed (including omitted fields, unknown-kind fallbacks, pending-cutover rebind/pin, missing-artifact/mismatched-workload comparison failures, and public-safety scanning). |
| Bidirectional refusal & trust-preserving healing test | `cargo nextest run --locked --tests -E 'test(/floor_cutover_refusal_and_trust_preserving_healing_in_both_directions/)'` | **PASS** — `1/1` passed (`0.198 s`), verifying `Ahead`/`Behind` refusal guidance without `"version"`/`"floor"`, `Peer.behind`, grant & identity preservation, and healing with zero second ceremony. |
| Size comparison (self-check) | `release_baselines size-compare docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json --fail-on-budget` | **PASS** — all 4 artifacts present and within budget (`+0 B`, `+0` duplicate crate families). |
| Repeated 256-join relay load comparison (3 consecutive runs) | `release_baselines relay-load --phase pre-phase-1 --out <CANDIDATE>` + `release_baselines load-compare docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json <CANDIDATE> --fail-on-budget` | **PASS (3/3)** — Repeat 1: `+3.00%` throughput (`1,811.70 MiB/s`), `+0.20%` mem/join (`722.7 KiB`); Repeat 2: `+3.75%` (`1,824.90 MiB/s`), `-0.06%` (`720.8 KiB`); Repeat 3: `-4.42%` (`1,681.23 MiB/s`), `+0.57%` (`725.4 KiB`); `0` join failures across all 3 runs. |
| Public-safety scan | `release_baselines check-public-safe docs/validation/1169-pairing-floor-and-baselines.md docs/validation/templates/phase-validation-report.md docs/validation/fixtures/synthetic-floor-147.json docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json` | **PASS** — `5/5` files clean (`OK`). |
| Formatting | `cargo fmt --check` | **PASS** — exit `0`. |
| Clippy | `cargo clippy --locked --all-targets -- -D warnings` | **PASS** — exit `0`, zero warnings across all targets and examples. |
| Full workspace tests | `cargo nextest run --locked --tests --no-fail-fast` | **11,536/11,537 passed** after re-running two transient parallel-load tests (`a_connection_that_ends_before_http2_begins_over_it_holds_nothing_up` and `distributed_relay_workload_and_simultaneous_recovery_separate_verification_from_signing`, both passed on rerun; 27 skipped). Sole failure is the pre-existing `main` baseline failure `shaman::relay_system::a_server_reaches_its_relays_through_the_system_proxy_and_trust_and_logs_nothing_of_them` (log output from `crates/shaman-pairing/src/relay/v2.rs`, untouched by this issue). |

---

## 6. Limitations and remaining environment captures

- Size baselines for Linux (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`) and Windows (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`) require those target runners/hosts and can be captured with the exact `release_baselines size-measure` command above.
- Large-scale Linux relay tests (8,192 concurrent connections, 256 joins/account bursts, real NAT topologies, and multi-shard deployments) and physical iPhone 1-hour settled-viewing energy/standby measurements remain separate phase validation obligations under Spec #1168 and physical release holds (#1179, #1192, #1202, #1210).
- Preceding-floor real-binary refusal and healing (`--preceding-bin`) activates automatically in `.github/workflows/build.yml` as soon as `rebind-floor` shifts floor 147 into `preceding_floor` at the Layer 1 cutover (#1177); the underlying bidirectional refusal and trust-preserving healing mechanics are already verified deterministically on every CI platform by `serving::tests::floor_cutover_refusal_and_trust_preserving_healing_in_both_directions`.
