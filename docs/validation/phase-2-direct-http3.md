# Phase 2 Validation Report: Direct HTTP/3 and Session Recovery

> **Release sign-off status (physical hardware): NOT YET PERFORMED.**
>
> Automated CI checks, loopback rehearsals, simulator runs, and closed implementation issues never grant Phase 2 release approval.
> Physical installed-build observations across real macOS, Linux, Windows, and iPhone devices, explicit investigation/ratification of release size budgets, and explicit maintainer ratification under [`#1192`](https://github.com/jake-tucker/shaman/issues/1192) are required before shipping Phase 2.
>
> Spec: [Spec #1168](https://github.com/jake-tucker/shaman/issues/1168) · Verification matrix: [Decision #1164](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110) · Verification gate: [`#1191`](https://github.com/jake-tucker/shaman/issues/1191) · Physical release hold: [`#1192`](https://github.com/jake-tucker/shaman/issues/1192) · Hardware identity custody baseline: [0987-hardware-identity.md](0987-hardware-identity.md) · Maintained QUIC patches: [quic-dependency-patches.md](../quic-dependency-patches.md)

---

## 1. Publication privacy checklist

All items verified before committing this report:

- [x] Public source revision(s) and toolchain versions only.
- [x] Anonymous environment categories only (`macOS aarch64`; pending `Linux x86_64/aarch64`, `Windows 11 x86_64/aarch64`, and `physical iPhone`).
- [x] All commands use placeholders (`<FLOOR_151_BIN>`, `<FLOOR_147_BIN>`, `<TARGET>`, `<DISPOSABLE_CHANNEL>`, `<DEVICE_UDID>`, `<CANDIDATE_SIZE_JSON>`, `<CANDIDATE_LOAD_JSON>`).
- [x] Synthetic fixtures only (RFC 5737 `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`, `.example`/`.example.com`, deterministic synthetic keys and invites).
- [x] Excluded: real names, hostnames, private/public IPs, stable device identifiers, real 64-hex fingerprints, credentials, tokens, secrets, personal paths, and private payloads.
- [x] Raw traces, packet captures, and simulator result bundles kept private outside this repository.
- [x] Verified clean with `cargo run --locked --example release_baselines -- check-public-safe docs/validation/phase-2-direct-http3.md docs/validation/baselines/phase-2-*.json` and enforced in CI (`.github/workflows/build.yml`).

---

## 2. Build and environment metadata

| Field | Value |
| --- | --- |
| Phase | `phase-2` (Direct HTTP/3, multipath handoffs, session recovery, and client controls · ADRs 0078, 0108, 0115–0124) |
| Candidate git revision | Base `a1e460e41933ebf42d49fca3f0c2e8050e960401` (`v0.6.0`, protocol `153` / floor `151`, branch `feature/phase-2-spec-sub-issues`) |
| Pinned floor git revision | `fbb388693b92775879aaf8bb1d280910126721d2` (`v0.5.17`, protocol `151` / floor `151`) |
| Preceding floor git revision (cutover) | `33d0338ef66215d7b90d179646e6ec5d3c789571` (`v0.5.15`, protocol `147` / floor `147`) |
| Rust toolchain | `1.99.1` |
| QUIC / HTTP/3 stack | Maintained local `patches/rustls` (`0.23.49`), `patches/noq-proto` (`1.7.0`), `patches/noq` (`1.7.0`), in-crate `h3_noq` + `h3` `=0.0.9` |
| Relay protocol | `unstable-2` (unchanged in Phase 2; `shaman-relay` links zero QUIC/`h3`/`noq` crates) |
| Anonymous environment categories (executed locally) | `macOS aarch64` (host Rust suites + iOS simulator suites on base `a1e460e41933`) |
| Pending environments | `Linux x86_64/aarch64` & `Windows x86_64/aarch64` CI/release captures; iOS `duo` / Pro Max simulator passes; physical macOS/Linux/Windows/iPhone hardware (`#1192`) |
| Recorded date (UTC) | `2026-12-18` |

---

## 3. Separation of automated CI evidence from physical release sign-off

| Evidence class | What it proves | Can it sign off Phase 2? |
| --- | --- | --- |
| **Automated CI & verification gates** (`.github/workflows/build.yml` + `phase_2_verification` + `pairing_floor_harness`) | Fallible QUIC mutual TLS 1.3 startup without AES-128 negotiation; exact `read_hs_in_space` encryption-level enforcement; all 16 ordered strategy pairs across AES-256-GCM and ChaCha20-Poly1305; non-blocking server and client signing suspension on a single-threaded Tokio runtime with negative control; shared 64-slot serving admission across TCP and QUIC; strict 3× pre-validation send budget enforcement under loss, Retry, migration, and failed sends; maintained `h3-noq` adapter and Axum/Tower pairing application parity with immediate `H3_REQUEST_CANCELLED` (`0x10c`) and zero-buffering SSE/NDJSON; coordinated multipath path reservation and both-scheduler failover; direct UDP binding, `"UDP didn't answer"` TCP fallback, 2-failure suppression, and TCP-win racing; single-publisher fencing, monotonic connection epochs, immediate stale-action disabling, `"Refreshing session"` single-stream stalls, and uncertain iPhone prompt duplicate protection; real compiled floor-151 ↔ 153 and preceding-147 interop; and earlier Phase 1 HTTP/2, LAN, and WSL guarantees. | **No.** Synthetic signers and loopback sockets never prove physical hardware custody latency, OS lock/suspend behavior, real Wi-Fi/cellular/firewall handoffs, or iPhone 1 h standby energy. |
| **Physical native signer, handoff & standby validation** (Sections 9–10 below) | Real Apple Secure Enclave (macOS 26+ and physical iPhone), real Windows 11 TPM 2.0 + KSP/DPAPI, and real Linux `/dev/tpmrm0` executing suspended QUIC TLS 1.3 signing under concurrent TCP + QUIC arrivals while established HTTP/3 streams progress unimpeded, plus physical macOS/Linux/Windows/iPhone direct HTTP/3 handoffs, blocked-UDP firewall fallback, and 1 h iPhone standby energy/traffic under [`#1192`](https://github.com/jake-tucker/shaman/issues/1192). | **Yes — required before Phase 2 release.** |

---

## 4. Reproducible commands (placeholders)

```sh
# 1. Pairing wire schema and pinned floor manifest guard
cargo run --locked --bin shaman-pairing-wire -- check
cargo run --locked --bin shaman-pairing-wire -- check-floor

# 2. Real compiled floor-151 (v0.5.17) and predecessor floor-147 (v0.5.15) bidirectional harness
cargo build --locked --package shaman --bin shaman --example pairing_floor_harness
./target/debug/examples/pairing_floor_harness build-floor \
  --slot current --manifest crates/shaman-pairing-wire/pairing-floor.json \
  --out <FLOOR_151_BIN> --target-dir <FLOOR_151_TARGET_DIR>
./target/debug/examples/pairing_floor_harness build-floor \
  --slot preceding --manifest crates/shaman-pairing-wire/pairing-floor.json \
  --out <FLOOR_147_BIN> --target-dir <FLOOR_147_TARGET_DIR>
./target/debug/examples/pairing_floor_harness run \
  --old-bin <FLOOR_151_BIN> \
  --current-bin ./target/debug/shaman \
  --preceding-bin <FLOOR_147_BIN> \
  --manifest crates/shaman-pairing-wire/pairing-floor.json --json

# 3. Retained Phase 2 regression suites (startup, 16x2 matrix, gated signing, pre-send credit,
#    H3 streams/cancellation, pairing app parity, multipath schedulers, direct UDP/racing,
#    subscription recovery, and thin-client recovery & uncertain prompts)
cargo nextest run --locked --tests --no-fail-fast --target <TARGET> --no-tests=fail \
  -E '(package(shaman-quic) & (binary(stock_failures_and_validation) | binary(security_and_facts) | binary(strategy_suite_matrix) | binary(suspended_signing_and_admission) | binary(pre_validation_budget_and_loss) | binary(h3_streams_and_cancellation) | binary(h3_pairing_application) | binary(multipath_coordination) | binary(direct_udp_and_racing))) | (package(shaman-pairing) & (binary(connection_recovery) | binary(direct_quic_racing))) | (package(shaman-thin-client) & binary(integration) & (test(/^recovery::/) | test(/^drafts::/)))'

# 4. Repeatable Phase 2 100-pass, 100-real-socket-seed, and 10,000-virtual-clock-seed harness
cargo run --locked --target <TARGET> --example phase_2_verification -- \
  --runs 100 --seeds 100 --sim-seeds 10000 --markdown

# 5. Earlier Phase 1 guarantees (HTTP/2, strict native MdnsSdBackend, system tests, WSL)
SHAMAN_REQUIRE_NATIVE_MDNS=1 cargo nextest run --locked --tests --no-fail-fast --target <TARGET> --no-tests=fail \
  -E '(package(shaman-pairing-wire) & (binary(binary_fixtures) | binary(floor_compatibility))) | (package(shaman-pairing) & (binary(invite_v2) | binary(interactive_v1) | binary(hostname_dial) | binary(pairing_updates) | binary(phase_1_system))) | (package(shaman-thin-client) & test(lan_discovery)) | (package(shaman) & (test(/lan_discovery::tests::/) | test(/wsl_helpers/)))'
cargo run --locked --target <TARGET> --example phase_1_verification -- \
  --runs 100 --seeds 100 --sim-seeds 10000 --markdown

# 6. Release size capture and like-for-like comparison against pre-Phase 1 baseline
cargo run --locked --example release_baselines -- size-measure \
  --phase phase-2 --target <TARGET> --profile dist --include-ios \
  --out <CANDIDATE_SIZE_JSON>
cargo run --locked --example release_baselines -- size-compare \
  docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json \
  <CANDIDATE_SIZE_JSON> --fail-on-budget

# 7. Relay load rehearsal and comparison against pre-Phase 1 baseline + zero-QUIC relay audit
cargo run --release --locked --example release_baselines -- relay-load \
  --phase phase-2 --out <CANDIDATE_LOAD_JSON>
cargo run --locked --example release_baselines -- load-compare \
  docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json \
  <CANDIDATE_LOAD_JSON> --fail-on-budget
cargo tree --locked -p shaman-relay
cargo tree --locked --duplicates

# 8. Public-safety scan over validation reports and Phase 2 baselines
cargo run --locked --example release_baselines -- check-public-safe \
  docs/validation/phase-2-direct-http3.md \
  docs/validation/baselines/phase-2-*.json

# 9. iOS simulator checks (macOS with Xcode; omit SDKROOT for iOS targets)
env -u SDKROOT scripts/build-ios-core.sh
env -u SDKROOT scripts/ios-test.sh pro \
  -only-testing:ShamanUIUnitTests \
  -only-testing:ShamanTests \
  -only-testing:ShamanUITests/ServersTests \
  -only-testing:ShamanUITests/UnreachableTests \
  -only-testing:ShamanUITests/SessionTests \
  -only-testing:ShamanUITests/DraftTests \
  -only-testing:ShamanUITests/ColdStartTests \
  -only-testing:ShamanUITests/RelayLoginTests
env -u SDKROOT scripts/ios-test.sh duo -only-testing:ShamanUITests/PairingTests
```

---

## 5. Cross-release pairing floor compatibility matrix (real compiled binaries)

Executed on `macOS aarch64` (Rust `1.99.1`) using real compiled binaries built from `crates/shaman-pairing-wire/pairing-floor.json` over disposable channels with each binary's own matching local client. Floor `151` (`v0.5.17`, `fbb388693b92`) is a TCP-only Phase 1 reader/writer; current `153` (`v0.6.0`) advertises direct HTTP/3 (`q=<port>` and dual-port v2 records) and stays bidirectionally compatible down to floor `151`.

| Direction | Enrolment | Unknown-way skip / refusal | Health | Live updates | Listing | Live SSE session | Approval intervention | Follow-up prompt | Elapsed | Result |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | ---: | --- |
| `old-peer (151, TCP-only) -> current-server (153, direct HTTP/3)` | pass | pass | pass | pass | pass | pass | pass | pass | `824 ms` | **PASS** |
| `current-peer (153, direct HTTP/3) -> old-server (151, TCP-only)` | pass | pass | pass | pass | pass | pass | pass | pass | `718 ms` | **PASS** |

### Cutover refusal and trust-preserving healing (`preceding_floor = 147`, real `v0.5.15` binary)

| Direction | Refusal status | `Peer.behind` noted | Update guidance free of "version"/"floor" | Original identities, logins, grants, revocations & offers preserved | Healed after upgrade without second ceremony | Elapsed | Result |
| --- | --- | --- | --- | --- | --- | ---: | --- |
| `preceding-peer (147) -> current-server (153)` | `ahead` | yes | yes | yes | yes (offer settled cleanly) | `1,833 ms` | **PASS** |
| `current-peer (153) -> preceding-server (147)` | `behind` | n/a | yes | yes | yes (offer settled cleanly) | `1,790 ms` | **PASS** |

---

## 6. Automated scenarios, reliability counts, markers, and distributions

### 6.1 Repeatable 100-consecutive-pass and seeded simulation matrix (`phase_2_verification`)

Executed on `macOS aarch64` with real UDP and TCP sockets, real PQ mTLS 1.3 (`X25519MLKEM768` + ML-DSA-87), real `noq` + `h3` direct HTTP/3 (`H3PairingServer`, `H3PairingClient`, `H3Client`, `H3ServerConnection`), real `ClientMultipathCoordinator` + `ServerMultipathCoordinator`, real `DirectH3Dialer` + `PairingHttpClient` + `UdpSuppressionTable` + `ConnectivityObserver`, real `ServingHandshakeAdmission` (64 slots) + `IdentitySigner::signing_metrics()`, real `LanDiscoveryCache` and `ConnectivityHistory`, 100 seeded real-socket fault-matrix trials, and 10,000 deterministic virtual-clock simulation trials driving real production state machines (`noq-proto` `PreValidationBudget` + `on_transmit_failed`, `RoutePolicy` + `ServerRouteRegistry`, `UdpSuppressionTable` + `ConnectivityHistory`, `LanDiscoveryCache`, `Liveness` + `KeepalivePause` under paused Tokio virtual time, `ClientModel`, and `JitteredBackoff`) across **packet loss**, **packet reordering**, **asymmetric failure**, **direct route changes**, **blocked UDP**, **TCP win**, **stale route callbacks**, **connection loss**, and **one-stream stalls**. Wired into `.github/workflows/build.yml` across all five desktop CI targets (`Linux x86_64`, `Linux aarch64`, `macOS aarch64`, `Windows x86_64`, `Windows aarch64`).

| Scenario | Scope | Runs | Failures | p50 (ms) | p95 (ms) | p99 (ms) | Worst (ms) | Budget | Status |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `direct_h3_pairing_stream_controls_and_recovery` | `automated-real-sockets` | 100 | 0 | 15.532 | 17.773 | 19.379 | 25.505 | `0 failures` | **PASS** |
| `blocked_udp_tcp_fallback_and_tcp_win` | `automated-real-sockets` | 100 | 0 | 130.797 | 136.704 | 137.945 | 142.516 | `0 failures` | **PASS** |
| `return_to_direct_quic` | `automated-real-sockets` | 100 | 0 | 77.815 | 81.836 | 82.973 | 83.901 | `< 1,000 ms p95` | **PASS** |
| `direct_route_changes_multipath_same_stream` | `automated-real-sockets` | 100 | 0 | 5.586 | 6.707 | 6.958 | 7.000 | `< 500 ms p95` | **PASS** |
| `stale_route_callbacks_fencing` | `automated-real-sockets` | 100 | 0 | 16.981 | 21.058 | 22.619 | 23.131 | `0 failures` | **PASS** |
| `connection_loss_single_publisher_snapshot_recovery` | `automated-real-sockets` | 100 | 0 | 6.512 | 10.200 | 11.039 | 12.103 | `< 3,000 ms p95` | **PASS** |
| `one_stream_stall_keepalive_refresh` | `automated-real-sockets` | 100 | 0 | 0.690 | 0.932 | 0.988 | 0.997 | `0 failures` | **PASS** |
| `seeded_real_socket_fault_matrix` (all 9 fault classes) | `automated-seeded-real-sockets` | 100 | 0 | 23.339 | 107.809 | 109.332 | 109.413 | `0 failures` | **PASS** |
| `seeded_10k_virtual_clock_simulation` (all 9 fault classes, `<`/`==`/`>` boundaries) | `automated-seeded-virtual-clock` | 10000 | 0 | 0.083 | 0.735 | 1.086 | 2.324 | `0 failures` | **PASS** |

- **Total Phase 2 automated trials**: `10,800` runs (`700` ordinary consecutive passes + `100` real-socket seeded fault-matrix trials + `10,000` virtual-clock seeded trials), **`0` failures**, **`0` failing seeds**.
- **Marker invariants verified across all runs and seeds**:
  - Connection markers checked: `21,778` (preserved TLS exporter on surviving backup; monotonic connection epochs on total loss; real `CarrierKind` checks across direct HTTP/3, TCP fallback, and bounded late direct QUIC upgrade)
  - Stream markers checked: `11,122` (preserved `H3StreamId` across multipath switches; zero sequence gaps/duplicates; verified EOF/fencing on cut stream; isolated sibling stream on one-stream stall)
  - Publisher markers checked: `43,058` (single active publisher per epoch; local fencing of vanished producers before reopen)
  - Action markers checked: `51,944` (immediate stale-action disabling during `SilentStale`/`Reconnecting`/`Unreachable`/`RefreshingSession`; zero duplicate `ActId` admissions; clean re-enable after snapshot recovery)
  - **Total marker violations**: **`0`**

### 6.2 Useful output, controls, resource recovery, and CPU (`phase_2_verification`)

| Metric | Measured (`macOS aarch64`, loopback) | Target / Expectation | Status |
| --- | --- | --- | --- |
| First-frame latency (direct HTTP/3 SSE) | p50 `0.352 ms` · p95 `0.447 ms` · p99 `0.527 ms` · worst `0.542 ms` | Tracked (`< 500 ms` surviving backup / `< 3,000 ms` fresh recovery) | **PASS** |
| Control latency (prompt, approval, cancel over live HTTP/3) | p50 `0.348 ms` · p95 `0.450 ms` · p99 `0.500 ms` · worst `0.584 ms` | Tracked; zero duplicate `ActId` admission; peer-visible `0x10c` | **PASS** |
| Useful SSE output throughput (400 frames / 114,668 B across 100 runs) | `543.3 frames/s` (`152.1 KiB/s`, paced at 2 ms synthetic frame cadence) | Zero gaps, zero duplicates, zero whole-body buffering | **PASS** |
| Surviving-backup multipath switch to next useful frame | p50 `5.586 ms` · p95 `6.707 ms` · p99 `6.958 ms` · worst `7.000 ms` | `< 500 ms` p95 (provisional Spec #1168 budget) | **PASS** |
| Return to available direct QUIC from TCP fallback (late upgrade + `/health`) | p50 `77.815 ms` · p95 `81.836 ms` · p99 `82.973 ms` · worst `83.901 ms` | `< 1,000 ms` p95 (provisional Spec #1168 budget) | **PASS** |
| Connection-loss fresh direct HTTP/3 + snapshot recovery | p50 `6.512 ms` · p95 `10.200 ms` · p99 `11.039 ms` · worst `12.103 ms` | `< 3,000 ms` p95 (provisional Spec #1168 budget) | **PASS** |
| Resource & permit recovery (100 consecutive checks) | `100` passed / `0` failed: `active_handshakes = 0`, `available_slots = 64`, `waiting = 0` (from `IdentitySigner::signing_metrics()`), `active_h3_connections = 0`, `stopped_watchers = 0` | Full permit/task/watcher recovery on every run | **PASS** |
| Harness process CPU & memory (all 10,800 trials) | user `8,441.2 ms` · sys `3,052.5 ms` · peak RSS `33,161,216 B` (`31.62 MiB`) · open FDs after run `18` | Bounded CPU, memory, and socket/FD cleanup | **PASS** |

### 6.3 Retained automated coverage matrix (Phase 2 + verified earlier Phase 1 guarantees)

| Verification area | Automated suites / harnesses | CI job(s) | Local outcome (`macOS aarch64`) |
| --- | --- | --- | --- |
| QUIC startup, separate Initial/Retry protection, exact `read_hs_in_space`, security downgrade & leaf-token rejection | `shaman-quic::stock_failures_and_validation` (9), `shaman-quic::security_and_facts` (7) | `check` (all 5 targets) | **PASS** (`16/16`) |
| 16×2 ordered identity/cipher strategy matrix (`AES-256-GCM` & `ChaCha20-Poly1305`) on real sockets | `shaman-quic::strategy_suite_matrix` (2) | `check` (all 5 targets) | **PASS** (`2/2`, all 32 combinations) |
| Gated non-blocking signing, sync-stall negative control, shared 64-slot TCP+QUIC admission, 4/16 local reservations, 2:1 fairness, expiry & recovery | `shaman-quic::suspended_signing_and_admission` (10) | `check` (all 5 targets) | **PASS** (`10/10`) |
| Full 3× pre-validation send budget (7,200 / 10,800 caps, Retry, loss, migration, failed-send release) | `shaman-quic::pre_validation_budget_and_loss` (14) | `check` (all 5 targets) | **PASS** (`14/14`) |
| HTTP/3 streams, bounded flow control, SSE/NDJSON/partial uploads, immediate `H3_REQUEST_CANCELLED` (`0x10c`) & code-zero negative control | `shaman-quic::h3_streams_and_cancellation` (13) | `check` (all 5 targets) | **PASS** (`13/13`) |
| Real Axum/Tower pairing application parity, stale enrolment, live permissions/revocation, posture ceilings & compression | `shaman-quic::h3_pairing_application` (11) | `check` (all 5 targets) | **PASS** (`11/11`) |
| Path exhaustion, spare replacement reservation, both QUIC schedulers, silent one-way failover & policy cuts | `shaman-quic::multipath_coordination` (15) | `check` (all 5 targets) | **PASS** (`15/15`) |
| Direct TCP-first/UDP binding (`serving.udpPort`), HTTP/3-vs-TCP racing, `"UDP didn't answer"` 2-failure suppression, bounded late upgrade & cuts | `shaman-quic::direct_udp_and_racing` (8), `shaman-pairing::direct_quic_racing` (12) | `check` (all 5 targets) | **PASS** (`20/20`) |
| Subscription recovery, single-publisher fencing, lower post-restart revisions, in-flight request preservation & lost-reply non-replay | `shaman-pairing::connection_recovery` (13) | `check` (all 5 targets) | **PASS** (`13/13`) |
| Thin-client recovery across network/scene changes, stale callbacks, `"Refreshing session"`, and uncertain iPhone prompt duplicate protection | `shaman-thin-client::integration` (`recovery::` & `drafts::`) (22) | `check` (all 5 targets) | **PASS** (`22/22`) |
| iOS simulator unit, keychain/core, and single-device UI suites (`ShamanUIUnitTests`, `ShamanTests`, `ShamanUITests`) | `scripts/ios-test.sh pro` (`ShamanUIUnitTests`, `ShamanTests`, `ServersTests`, `UnreachableTests`, `SessionTests`, `DraftTests`, `ColdStartTests`, `RelayLoginTests`) | `ios.yml` | **PASS** (`ShamanUIUnitTests` `288/288` + `ShamanTests` + 6 `ShamanUITests` suites on base `a1e460e41`, zero `ios/` or `shaman-thin-client/` changes since; `duo` / Pro Max runs pending) |
| Repeatable Phase 2 100-pass & 10,100-seed simulation harness | `phase_2_verification --runs 100 --seeds 100 --sim-seeds 10000` | `check` (all 5 targets) | **PASS** (`10,800/10,800`) |
| Cross-release pairing wire schema, floor manifest & real compiled floor-151 ↔ 153 (+ 147 refusal/healing) | `shaman-pairing-wire` (`check`, `check-floor`, `binary_fixtures` (5), `floor_compatibility` (10)), `pairing_floor_harness` | `pairing-wire`, `pairing-floor`, `check` | **PASS** |
| Earlier Phase 1 HTTP/2, strict native `MdnsSdBackend` (`SHAMAN_REQUIRE_NATIVE_MDNS=1`), invite fixtures, LAN discovery & WSL guarantees | `shaman-pairing` (`invite_v2` 17, `interactive_v1` 8, `hostname_dial` 10, `pairing_updates` 13, `phase_1_system` 8), `shaman-thin-client` `lan_discovery` (2), `shaman` (`lan_discovery::tests::` & `wsl_helpers`, 26), `phase_1_verification` | `check` (all 5 targets) | **PASS** (`99/99` nextest + `10,800/10,800` `phase_1_verification`) |

---

## 7. Release size comparison (like-for-like, separate per artifact)

Machine-readable snapshots:
- Pre-Phase 1 baseline: `docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json` (`33d0338ef662`, `v0.5.15`, Rust `1.99.1`)
- Phase 1 snapshot: `docs/validation/baselines/phase-1-aarch64-apple-darwin.json` (`79f4f2e2f712`, `v0.5.16`, Rust `1.99.1`)
- Phase 2 candidate: `docs/validation/baselines/phase-2-aarch64-apple-darwin.json` (`a1e460e41933`, `v0.6.0`, Rust `1.99.1`)

Checked with `release_baselines size-compare ... --fail-on-budget`:

| Artifact | Pre-Phase 1 (`v0.5.15`) | Phase 1 (`v0.5.16`) | Phase 2 (`v0.6.0`) | Phase 1 → 2 delta | Cumulative delta (pre-Phase 1 → Phase 2) | Cumulative target | Status |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `shaman` (stripped, `dist`) | `66,881,024 B` (`63.783 MiB`) | `69,363,152 B` (`66.150 MiB`) | `82,590,752 B` (`78.765 MiB`) | `+13,227,600 B` (`+12.615 MiB`) | `+15,709,728 B` (`+14.982 MiB`) | `+5.0 MiB` | **OVER BUDGET — see investigation below** |
| `shaman-relay` (stripped, `dist`) | `7,834,416 B` (`7.471 MiB`) | `7,834,416 B` (`7.471 MiB`) | `7,834,496 B` (`7.472 MiB`) | `+80 B` (`+0.000 MiB`) | `+80 B` (`+0.000 MiB`) | `+2.0 MiB` | **within budget** |
| `libshaman_thin_client.a` (iOS Rust archive, `size`) | `21,272,216 B` (`20.287 MiB`) | `22,306,312 B` (`21.273 MiB`) | `25,202,200 B` (`24.035 MiB`) | `+2,895,888 B` (`+2.762 MiB`) | `+3,929,984 B` (`+3.748 MiB`) | `+5.0 MiB` | **within budget** |
| `Shaman.app/Shaman` (linked iOS executable, `Release`) | `23,646,288 B` (`22.551 MiB`) | `24,937,360 B` (`23.782 MiB`) | `33,295,712 B` (`31.753 MiB`) | `+8,358,352 B` (`+7.971 MiB`) | `+9,649,424 B` (`+9.202 MiB`) | `+3.0 MiB` | **OVER BUDGET — see investigation below** |

### Budget-miss investigation & dependency audit (Decision #1164)

1. **`shaman-relay` and `libshaman_thin_client.a` are within budget**:
   - `shaman-relay` links **zero** QUIC, `noq`, `noq-proto`, `h3`, or `shaman-quic` crates (verified via `cargo tree --locked -p shaman-relay`) and grew by only `+80 B`.
   - `libshaman_thin_client.a` — which links the complete Phase 2 Rust QUIC + HTTP/3 stack (`shaman-quic`, `noq`, `noq-proto`, `h3`) — grew by `+2.762 MiB` from Phase 1 to Phase 2 (`+3.748 MiB` cumulative vs `+5.0 MiB` budget, **within budget**), even while also absorbing `v0.6.0` Mermaid/visuals support in `crates/shaman-thin-client`.
2. **Why `shaman` (`+14.982 MiB` cumulative) and `Shaman.app/Shaman` (`+9.202 MiB` cumulative) exceeded the pre-Phase-1 cumulative target**:
   - Between the `v0.5.16` Phase 1 baseline (`79f4f2e2f712`) and the `main` base of Phase 2 (`1077d9292`, `v0.6.0+`), substantial **non-transport features** merged onto `main`:
     - `#1211` (`711ca5ea5`): Mermaid diagram parser/layout (`mmdflux` + `pest`), interactive/exportable HTML visuals, managed headless preview browser CDP support, and bundled visual JS libraries (`assets/visual-libs/`, `4.5 MiB`).
     - `#1227` & `#1233` (`31a9dc64a`..`1077d9292`): iOS WebKit interactive HTML visuals, Mermaid viewers, live snapshots, and standalone visual export (Mach-O `size -m` shows `Shaman.app/Shaman` has `__TEXT = 16.40 MB` and `__LINKEDIT = 16.15 MB`).
3. **Duplicate crate audit (`cargo tree --locked --duplicates`)**:
   - `43` duplicate crate families in pre-Phase 1 / Phase 1 → **`47` duplicate crate families** in Phase 2 (`+4`: `block-buffer`, `object`, `siphasher`, `smallvec`):
     - `object` (`0.37.3` vs `0.39.1`): pulled in by **`mmdflux` (`v0.6.0` Mermaid visuals)** via `pest -> pest_stack_guard -> psm -> ar_archive_writer`, unrelated to Phase 2 QUIC.
     - `block-buffer` (`0.10.4` vs `0.12.1`): pulled in by `noq-proto` (`aes-gcm 0.11 -> cipher 0.5 -> block-buffer 0.12`).
     - `siphasher` (`1.0.4`) and `smallvec` (`1.16.3`): single version unified with distinct feature sets across `noq-proto`'s `fastbloom` vs `uniffi_meta` / workspace crates.
4. **Action required under `#1192`**: Because `release_baselines size-compare --fail-on-budget` exits nonzero against the pre-`v0.6.0` snapshot, explicit maintainer ratification (or re-anchoring the non-transport `v0.6.0` visuals baseline) is required before Phase 2 release approval.

---

## 8. Relay load, resource costs, and iPhone standby energy

Machine-readable snapshots:
- Pre-Phase 1 baseline: `docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json` (`b32cf0ddbd3e`, `unstable-2`)
- Phase 2 candidate: `docs/validation/baselines/phase-2-relay-load-macos-arm64.json` (`a1e460e41933`, `unstable-2`)

Verified with `release_baselines load-compare ... --fail-on-budget` (exit `0`):

| Metric | Pre-Phase 1 baseline | Phase 2 candidate | Delta | Target | Scope |
| --- | ---: | ---: | ---: | --- | --- |
| Active joins / configured caps | `256 / 8,192 / 256` (`0` failures) | `256 / 8,192 / 256` (`0` failures) | — | `8,192 conns, 256 joins/account` | `loopback-rehearsal (macOS aarch64)` |
| Sustained payload (`5` iterations × `128 MiB` bidirectional) | `640.0 MiB` | `640.0 MiB` | — | like-for-like | `loopback-rehearsal (macOS aarch64)` |
| Byte throughput (median; min–max) | `1,758.95 MiB/s` (`1,533.23`–`1,768.13`) | `1,939.01 MiB/s` (`1,612.38`–`1,991.81`) | `+10.24%` | `<= 10% regression` | `loopback-rehearsal (macOS aarch64)` |
| Join latency (p50 / p95 / p99 / worst) | `42.393 / 47.775 / 49.093 / 49.228 ms` | `41.891 / 46.338 / 47.111 / 48.629 ms` | `-1.437 ms p95` | tracked | `loopback-rehearsal (macOS aarch64)` |
| Memory per active join (RSS delta / `256`) | `721.2 KiB/join` (`189,071,360 B`) | `720.1 KiB/join` (`188,776,448 B`) | `-0.16%` | `<= +20%` | `loopback-rehearsal (macOS aarch64)` |
| Process peak RSS / CPU (`user / sys`) / peak FDs | `242.52 MiB` · `1,881 / 1,541 ms` · `1,053` FDs | `242.22 MiB` · `1,745 / 1,522 ms` · `1,051` FDs | — | tracked | `loopback-rehearsal (macOS aarch64)` |
| Packet throughput & CPU (Phase 3+) | `n/a` | `n/a` | `n/a` | Phase 3+ | `n/a` |
| Relay verifications (ok / shed) vs endpoint signatures | `521 / 0` vs `1,033` | `521 / 0` vs `1,033` | — | separated | `loopback-rehearsal (macOS aarch64)` |
| Linux 8,192-connection relay scale workload | `not yet performed` | `not yet performed` | — | `8,192 conns, 256 joins/account` | **pending Linux scale (`#1192`)** |
| iPhone 1 h settled-viewing standby (Wi-Fi / cellular) | `not yet performed` | `not yet performed` | — | `<= 5% extra energy, <= 100 KiB/h, 0 in background/Low Data Mode` | **pending physical iPhone (`#1192`)** |

---

## 9. Native signer physical checks for QUIC / direct HTTP/3 (#1182, #1192)

Always use installed release builds on isolated disposable channels (`<DISPOSABLE_CHANNEL>`), never `cargo run` or debug builds (which default to software ML-DSA-87 in a private file). Mark each row `passed`, `failed`, `unavailable (<reason>)`, or `not yet performed`.

### 9.1 Cross-platform native signing progress under load (all serving OSes + physical iPhone)

| # | Check | How (installed release build on `<DISPOSABLE_CHANNEL>`) | Status |
| ---: | --- | --- | --- |
| QN1 | Established HTTP/3 stream progress during native hardware signing burst | Keep an active HTTP/3 session stream and sibling request open on a paired server using its native hardware identity, then trigger a burst of concurrent QUIC Initials and direct TCP PQ mTLS handshakes (including invalid/unauthenticated arrivals) competing for the single hardware signing thread. Record sibling HTTP/3 p95/worst latency, QUIC ACK continuity, and zero stream stalls while new handshakes queue. | not yet performed |
| QN2 | Shared 64-slot serving admission & overload recovery across TCP + QUIC | Saturate serving handshake slots using mixed TCP and QUIC openings against the real native signer until excess arrivals shed transiently. Confirm established HTTP/3 and HTTP/2 streams stay responsive, zero trust/pairing/key state is modified, all 64 slots return when load clears, and fresh QUIC and TCP connections establish cleanly. | not yet performed |
| QN3 | Local priority reservation & inbound relay classification | While inbound QUIC/TCP handshakes saturate the 16-place waiting queue of the native signer, initiate a local pairing / outbound remote connection (`SignOrigin::Local`) and a relay-requested join (`SignOrigin::Inbound`). Confirm local work reclaims waiting capacity and completes promptly while relay-requested joins remain classified as inbound. | not yet performed |
| QN4 | Queued cancellation, carried deadline & zero weaker retries | Cancel queued QUIC and TCP handshakes and expire carried deadlines under native hardware load; confirm waiting capacity frees immediately, late native results are discarded without spawning a second worker, and every completed handshake preserves the exact loaded hardware/hybrid strategy with zero fallback to software or weaker algorithms. | not yet performed |

### 9.2 Platform-specific native signer checks over QUIC

| # | Platform | Strategy & native custody | What to verify over direct QUIC / HTTP/3 | Status |
| ---: | --- | --- | --- | --- |
| QN-M1 | Apple silicon Mac (`macOS 26+`) | Secure Enclave `hardware` ML-DSA-87 (`0x0906`) | Serving and client QUIC mutual TLS 1.3 over Secure Enclave ML-DSA-87; zero Keychain prompts across bare `shaman` and `Shaman.app`; sibling HTTP/3 stream advances while concurrent QUIC/TCP arrivals queue on the single SE worker. | not yet performed |
| QN-M2 | Apple silicon Mac (`macOS 26+`) | Secure Enclave `hardware` ML-DSA-65 (`0x0905`) and `hybrid` (SE P-256 + keychain ML-DSA-65, `0xFE45`) | Verify both ML-DSA-65 and hybrid composite proofs execute as one job per hardware worker over QUIC; verify locked keychain over SSH fails transiently with remediation and zero software downgrade, then resumes cleanly after `security unlock-keychain`. | not yet performed |
| QN-I1 | Physical iPhone (`iOS 26+`, thin client) | Secure Enclave `hardware` ML-DSA-87 (`0x0906`) and ML-DSA-65 (`0x0905`) | Client-side suspended QUIC signing during direct HTTP/3 reconnect and lock/unlock transitions; confirm established streams/UI cancellation remain responsive, zero weaker retries occur, and background/scene recovery respects the shared signing budget. | not yet performed |
| QN-W1 | Windows 11 (`x86_64` & `arm64`, physical TPM 2.0) | `hybrid` (TPM 2.0 `PCPKSP` P-256 + Software KSP / DPAPI ML-DSA-65, `0xFE45`) | Both halves execute as one job on the single hardware worker over QUIC with zero UAC/`NTE_BAD_FLAGS` prompts; sleep/resume triggers at most one handle reopen (`reopens == 1`) with no key loss; sibling HTTP/3 streams advance while new QUIC/TCP handshakes queue behind TPM signing. | not yet performed |
| QN-L1 | Linux (`x86_64` & `aarch64`, physical `/dev/tpmrm0`) | `hybrid` (`/dev/tpmrm0` P-256 + TPM-sealed ML-DSA-65, `0xFE45`) | Headless `systemd --user` QUIC serving over `/dev/tpmrm0`; suspend and resume the host while serving and confirm single handle reopen recovers QUIC and TCP handshakes without trust loss or software fallback; record exact observed TPM error code (`TPM_RC_HANDLE` / `EIO` / `ENODEV`) anonymously. | not yet performed |
| QN-SW1 | All desktop serving OSes | `software` ML-DSA-87 (`system` and `file` tiers, explicit consent) | Bounded parallel CPU software workers enforce the exact same 16-place waiting queue, 4 local reservations, 2:1 fairness, cancellation, and shared 64-slot admission across TCP and QUIC without saturating all host cores or stalling established streams. | not yet performed |

### 9.3 Recorded native signer measurements (pending physical runs)

| Metric | Target / Expectation | macOS arm64 | Linux x86_64/arm64 | Windows 11 x64/arm64 | Physical iPhone | Status |
| --- | --- | --- | --- | --- | --- | --- |
| Sibling HTTP/3 p95 / worst latency during signing burst | Unstalled (bounded by RTT, not hardware queue depth) | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |
| Native signing queue delay / execution max (`local` vs `inbound`) | Within 5 s cap; local prioritised 2:1 with 4 reserved slots | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |
| Handle reopen count on suspend/resume | `<= 1` per job, zero weaker retries | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |
| Permit recovery after overload / cancel / expiry | `active_handshakes == 0`, `available_slots == 64`, `waiting == 0` | `<pending>` | `<pending>` | `<pending>` | `<pending>` | not yet performed |

---

## 10. Pending physical evidence & reproducible installed-build checklists (Release Hold `#1192`)

> **Missing physical evidence holds the Phase 2 release.** Complete every checklist below on installed release builds across physical machines and record anonymous observations under [`#1192`](https://github.com/jake-tucker/shaman/issues/1192) before ratifying Phase 2.

### 10.1 Missing evidence flagged explicitly

1. **Non-macOS CI runner runs & release size snapshots**: Capture CI `check` passes (including all 136 Phase 2 regression tests, `phase_2_verification --runs 100 --seeds 100 --sim-seeds 10000`, and `SHAMAN_REQUIRE_NATIVE_MDNS=1`) and like-for-like `release_baselines size-measure --phase phase-2 --profile dist` snapshots on `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, and `aarch64-pc-windows-msvc`.
2. **Native hardware signer checks (`QN1`–`QN4`, `QN-M1`, `QN-M2`, `QN-I1`, `QN-W1`, `QN-L1`, `QN-SW1`)**: Execute Section 9 on physical Apple silicon Mac, physical iPhone, Windows 11 TPM 2.0, and Linux `/dev/tpmrm0`.
3. **Physical direct HTTP/3 handoffs & blocked-UDP fallback**: Execute 20 trials per principal physical handoff (surviving backup `< 500 ms` p95, return to direct QUIC `< 1 s` p95, total path loss + fresh snapshot `< 3 s` p95) across real macOS, Linux, Windows, and physical iPhone networks.
4. **Physical iPhone lifecycle, uncertain prompts, and 1 h standby energy/traffic**: Verify Wi-Fi ↔ cellular, VPN toggle, lock/unlock, background expiry, app relaunch, Low Data Mode, explicit unchanged retry vs edited prompt, and 1 h settled-viewing standby (`<= 5%` extra energy, `<= 100 KiB/h`, `0 B` in background/Low Data Mode).
5. **Release size budget ratification**: Maintainer review of the `shaman` (`+14.982 MiB`) and `Shaman.app/Shaman` (`+9.202 MiB`) pre-Phase-1 cumulative deltas caused primarily by intervening `v0.6.0` visuals/Mermaid features (`#1211`, `#1227`, `#1233`) vs the `+2.762 MiB` Phase 1 → 2 Rust core delta (`libshaman_thin_client.a` within budget).
6. **Linux 8,192-connection relay scale & real-NAT topology simulations**: Pending Linux scale host execution prior to general availability.

### 10.2 Installed-build direct HTTP/3 & blocked-UDP firewall checklist

- [ ] **macOS, Linux, Windows UDP listener bind (`serving.udpPort`)**: Enable serving on an installed release build (`<DISPOSABLE_CHANNEL>`); verify TCP binds first, default UDP matches the actual TCP port (or falls back to OS-assigned), explicit `serving.udpPort` binds strictly with clear explanation and open TCP on conflict, and DNS-SD TXT advertises `q=<port>` while serving details show actual TCP and UDP ports and per-peer paths.
- [ ] **Blocked UDP / firewall fallback (`"UDP didn't answer"`)**: Block inbound UDP on the serving port via macOS pf / Windows Defender Firewall / Linux `nftables` while keeping TCP open; confirm automatic fallback to direct HTTP/2 over TCP, diagnostic copy reads `"UDP didn't answer"` without guessing a firewall cause, two consecutive failures activate 5-minute in-memory suppression preferring TCP immediately, and clearing the block or switching networks restores direct HTTP/3 cleanly.
- [ ] **Direct HTTP/3 handoffs (20 trials per handoff)**: Pair physical iPhone and desktop clients over direct HTTP/3; switch Wi-Fi SSID / DHCP IP / VPN and verify: (a) surviving validated backup keeps the exact HTTP/3 connection and stream alive (`< 500 ms` p95), (b) total path loss immediately disables Send/Stop/Approval controls, shows `"Reconnecting"` at 1 s and `"Unreachable"` at 3 s, and restores via fresh direct HTTP/3 + authoritative snapshot (`< 3 s` p95) without replaying uncertain prompts, and (c) returning to direct QUIC upgrades cleanly (`< 1 s` p95).
- [ ] **Cross-release floor `151 ↔ 153` installed-build check**: Pair a real installed Phase 1 (`v0.5.17`, protocol `151`) binary with a Phase 2 (`v0.6.0`, protocol `153`) binary in both directions and verify enrolment, live updates, session streaming, approval interventions, and follow-up prompts without error.

### 10.3 Installed-build physical iPhone network, lock, background, and standby checklist

- [ ] **Network transitions**: Walk physical iPhone (`<DEVICE_UDID>`) through Wi-Fi → cellular, cellular → Wi-Fi, airplane mode → online, and VPN connect/disconnect while viewing both active and settled sessions; confirm immediate stale-action disabling, preserved reading position and editable draft, and silent recovery once connected.
- [ ] **Uncertain prompt retry**: Cut network mid-Send on physical iPhone; verify draft stays editable with uncertain-delivery notice, explicit unchanged retry reuses the original prompt ID without duplicating the turn on the server, and editing the text starts a fresh prompt ID.
- [ ] **Lock, overlays, background & relaunch**: Test Notification Center/Control Center overlays (no background teardown), genuine background departure (flushes drafts, stops discovery/probes/standby, allows primary connection to survive naturally), return from background (discards temporary candidates even at the same address, refreshes visible snapshots first), and force-quit relaunch (restores navigation and drafts without persisting transcripts).
- [ ] **One-stream stall (`"Refreshing session"`)**: Stall a single visible session stream while keeping the connection and a sibling stream live; verify `"Refreshing session"` appears after 30 s (including 10 s keepalives) with stale actions disabled on that session alone, sibling sessions remain usable, and a fresh snapshot clears the banner quietly.
- [ ] **1 h settled-viewing standby (Wi-Fi and cellular, Instruments Energy + Network)**: Run paired 1 h comparisons with and without standby; confirm `<= 5%` relative extra energy, `<= 100 KiB/h` extra traffic per connection, recorded radio wakeups, and `0 B` standby traffic in background or Low Data Mode.

---

## 11. Failures, limitations, and maintainer decision

- **Failures observed**:
  - **Automated correctness, transport, recovery, interop, and relay load**: **`0` failures** across all 136 Phase 2 regression tests, 99 Phase 1 regression tests (including strict `SHAMAN_REQUIRE_NATIVE_MDNS=1`), 10,800 `phase_2_verification` trials (`0` marker violations, `100/100` resource recovery), 10,800 `phase_1_verification` trials, iOS simulator suites (`ShamanUIUnitTests` 288/288, `ShamanTests`, and `ServersTests`/`UnreachableTests`/`SessionTests`/`DraftTests`/`ColdStartTests`/`RelayLoginTests` verified on base `a1e460e41` with no subsequent `ios/` or `shaman-thin-client/` edits), real compiled floor-151 ↔ 153 (+ 147 refusal/healing) `pairing_floor_harness`, and sustained 256-join `release_baselines relay-load` (`load-compare --fail-on-budget` exit `0`).
  - **Release size budget miss (pre-Phase-1 cumulative comparison)**: `release_baselines size-compare docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json docs/validation/baselines/phase-2-aarch64-apple-darwin.json --fail-on-budget` exited nonzero because `shaman` (`+14.982 MiB` vs `+5.0 MiB`) and `Shaman.app/Shaman` (`+9.202 MiB` vs `+3.0 MiB`) exceeded cumulative pre-Phase-1 budgets, while `shaman-relay` (`+80 B` vs `+2.0 MiB`) and `libshaman_thin_client.a` (`+3.748 MiB` cumulative / `+2.762 MiB` Phase 1→2 vs `+5.0 MiB`) stayed within budget. As documented in Section 7, the excess growth originates primarily from non-transport `v0.6.0` Mermaid/HTML visual features (`#1211`, `#1227`, `#1233`) merged onto `main` after Phase 1 rather than from Phase 2 QUIC; requires explicit maintainer ratification or baseline re-anchoring under [`#1192`](https://github.com/jake-tucker/shaman/issues/1192).
- **Limitations / unrun environments**:
  - Linux (`x86_64`, `aarch64`) and Windows (`x86_64`, `aarch64`) CI runs, non-macOS `dist` release size snapshots, iOS `duo` / Pro Max simulator runs, Linux 8,192-connection relay scale / real-NAT simulations, and all physical hardware checks (`QN1`–`QN-SW1`, physical handoffs, blocked-UDP firewall tests, iPhone lifecycle and 1 h standby energy) remain pending CI runners and [`#1192`](https://github.com/jake-tucker/shaman/issues/1192).
- **Maintainer ratification**: `NOT YET RATIFIED` (held by [`#1192`](https://github.com/jake-tucker/shaman/issues/1192); update only after physical evidence review and release size budget disposition).
