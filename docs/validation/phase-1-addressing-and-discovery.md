# Phase 1 Validation Report: Addressing and LAN Discovery

> **Release sign-off status (physical hardware): NOT YET PERFORMED.**
>
> Automated CI checks, loopback rehearsals, simulator runs, and closed implementation issues never grant Phase 1 release approval.
> Physical installed-build observations across real Macs, Linux and Windows machines, and physical iPhones, together with explicit maintainer ratification under [`#1179`](https://github.com/jake-tucker/shaman/issues/1179), are required before shipping Phase 1.
>
> Spec: [Spec #1168](https://github.com/jake-tucker/shaman/issues/1168) · Verification matrix: [Decision #1164](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110) · Verification issue: [`#1178`](https://github.com/jake-tucker/shaman/issues/1178) · Physical release hold: [`#1179`](https://github.com/jake-tucker/shaman/issues/1179)

---

## 1. Publication privacy checklist

All items verified before committing this report:

- [x] Public source revision(s) and toolchain versions only.
- [x] Anonymous environment categories only (`macOS aarch64`, `iOS 27.2 simulators`, pending `Linux x86_64/aarch64`, `Windows x86_64/aarch64`, and `physical iPhone`).
- [x] All commands use placeholders (`<FLOOR_BIN>`, `<PRECEDING_BIN>`, `<TARGET>`, `<BASELINE_JSON>`, `<CANDIDATE_JSON>`).
- [x] Synthetic fixtures only (RFC 5737 `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`, `.example`/`.example.com`, deterministic synthetic keys and invite fixtures).
- [x] Excluded: real names, hostnames, private/public IPs, stable device identifiers, real 64-hex fingerprints, credentials, tokens, secrets, personal paths, and private payloads.
- [x] Raw traces and simulator result bundles kept outside this repository.
- [x] Verified clean with `cargo run --locked --example release_baselines -- check-public-safe` and enforced in CI (`shaman-pairing-wire` `floor_compatibility` + `.github/workflows/build.yml`).

---

## 2. Build and environment metadata

| Field | Value |
| --- | --- |
| Phase | `phase-1` (Addressing and LAN discovery · ADRs 0078, 0115–0120, 0124) |
| Candidate git revision | Rebased onto `217c7b50b` (`main`, `v0.5.17`, branch `feature/phase-one-spec-subissues`) |
| Pinned floor git revision | `HEAD` pending cutover pin at merge to `main` (protocol `151` / floor `151`, `v0.5.17`) |
| Preceding floor git revision (cutover) | `33d0338ef66215d7b90d179646e6ec5d3c789571` (protocol `147` / floor `147`, `v0.5.15`) |
| Rust toolchain | `1.99.1` |
| Relay protocol | `unstable-2` (unchanged in Phase 1; zero QUIC advertisement) |
| Anonymous environment categories (executed locally) | `macOS aarch64`; `iOS 27.2 simulators (iPhone 18 Pro, iPhone Duo)` |
| Pending environments | `Linux x86_64/aarch64` & `Windows x86_64/aarch64` CI/release captures; physical macOS/Linux/Windows/iPhone hardware (`#1179`) |
| Recorded date (UTC) | `2026-12-17` |

---

## 3. Reproducible commands (placeholders)

```sh
# 1. Pairing wire schema and pinned floor manifest guard
cargo run --locked -p shaman-pairing-wire -- check
cargo run --locked -p shaman-pairing-wire -- check-floor

# 2. Real compiled floor-151 and predecessor floor-147 bidirectional harness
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
  --manifest crates/shaman-pairing-wire/pairing-floor.json

# 3. Phase 1 deterministic suites (fixtures, addressing, strict native MdnsSdBackend, thin client, system tests)
SHAMAN_REQUIRE_NATIVE_MDNS=1 cargo nextest run --locked --tests --no-fail-fast --target <TARGET> --no-tests=fail \
  -E '(package(shaman-pairing-wire) & (binary(binary_fixtures) | binary(floor_compatibility))) | (package(shaman-pairing) & (binary(invite_v2) | binary(interactive_v1) | binary(hostname_dial) | binary(pairing_updates) | binary(phase_1_system))) | (package(shaman-thin-client) & test(lan_discovery)) | (package(shaman) & test(/lan_discovery::tests::/))'

# 4. Repeatable 100-consecutive-pass, 100-real-socket-seed, and 10,000-virtual-clock-seed harness
cargo run --locked --target <TARGET> --example phase_1_verification -- \
  --runs 100 --seeds 100 --sim-seeds 10000 --markdown

# 5. Release size capture and like-for-like comparison against pre-Phase 1 baseline
cargo run --locked --example release_baselines -- size-measure \
  --phase phase-1 --target <TARGET> --profile dist --include-ios \
  --out <CANDIDATE_SIZE_JSON>
cargo run --locked --example release_baselines -- size-compare \
  docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json \
  <CANDIDATE_SIZE_JSON> --fail-on-budget

# 6. Relay load rehearsal and comparison against pre-Phase 1 baseline
cargo run --release --locked --example release_baselines -- relay-load \
  --phase phase-1 --out <CANDIDATE_LOAD_JSON>
cargo run --locked --example release_baselines -- load-compare \
  docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json \
  <CANDIDATE_LOAD_JSON> --fail-on-budget

# 7. Public-safety scan over validation reports, fixtures, and baselines
cargo run --locked --example release_baselines -- check-public-safe \
  docs/validation/1169-pairing-floor-and-baselines.md \
  docs/validation/1175-ios-lan-discovery-checklist.md \
  docs/validation/1177-phase-1-pairing-cutover.md \
  docs/validation/phase-1-addressing-and-discovery.md \
  docs/validation/templates/phase-validation-report.md \
  docs/validation/fixtures/*.json \
  docs/validation/baselines/*.json

# 8. iOS simulator checks (macOS with Xcode)
env -u SDKROOT scripts/build-ios-core.sh
env -u SDKROOT scripts/ios-test.sh pro -only-testing:ShamanUIUnitTests -only-testing:ShamanTests/PostQuantumKeychainTests -only-testing:ShamanTests/InfoTests
env -u SDKROOT scripts/ios-test.sh duo -only-testing:ShamanUITests/PairingTests
```

---

## 4. Cross-release pairing compatibility matrix (real compiled binaries)

Executed on `macOS aarch64` (Rust `1.99.1`) using real compiled binaries built from `crates/shaman-pairing-wire/pairing-floor.json` over disposable channels with each binary's own matching local client:

| Direction | Enrolment | Unknown-way skip / refusal | Health | Live updates | Listing | Live SSE session | Approval intervention | Follow-up prompt | Elapsed | Result |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | ---: | --- |
| `old-peer (151) -> current-server (151)` | pass | pass | pass | pass | pass | pass | pass | pass | `832 ms` | **PASS** |
| `current-peer (151) -> old-server (151)` | pass | pass | pass | pass | pass | pass | pass | pass | `844 ms` | **PASS** |

### Cutover refusal and trust-preserving healing (`preceding_floor = 147`, real `v0.5.15` binary)

| Direction | Refusal status | `Peer.behind` noted | Update guidance free of "version"/"floor" | Original identities, logins, grants, revocations & offers preserved | Healed after upgrade without second ceremony | Elapsed | Result |
| --- | --- | --- | --- | --- | --- | ---: | --- |
| `preceding-peer (147) -> current-server (151)` | `Ahead` | yes | yes | yes | yes (offer settled cleanly) | `2,542 ms` | **PASS** |
| `current-peer (151) -> preceding-server (147)` | `Behind` | n/a | yes | yes | yes (offer settled cleanly) | `1,951 ms` | **PASS** |

---

## 5. Automated scenarios, reliability counts, and distributions

### 5.1 Repeatable 100-consecutive-pass and seeded runs (`phase_1_verification`)

Executed on `macOS aarch64` with real TCP sockets on both direct and relay legs, real PQ mTLS 1.3 (`X25519MLKEM768` + ML-DSA-87), real HTTP/2, real `Redeemer` + `LanDiscoveryCache`, dual-stack same-port DNS IP-address churn (`127.0.0.1` <-> `::1` with unchanged hostname/port and zero `PairingUpdate`), compact QR + `rqrr` read-back, live 4-frame TLS stream exchanges for `shaman-interactive/1`, 100 real-socket seeded `<`/`==`/`>` deadline trials, and 10,000 deterministic virtual-clock seeded boundary/state-machine trials. Wired into `.github/workflows/build.yml` across all five desktop CI targets (`Linux x86_64`, `Linux aarch64`, `macOS aarch64`, `Windows x86_64`, `Windows aarch64`).

| Scenario | Scope | Runs | Failures | p50 (ms) | p95 (ms) | p99 (ms) | Worst (ms) | Budget | Status |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `lan_rediscovery_after_ip_change` | `automated-real-sockets` | 100 | 0 | 13.791 | 16.916 | 18.783 | 19.248 | `< 3,000 ms p95` | **PASS** |
| `listener_suspension_and_fresh_match_reopening` | `automated-real-sockets` | 100 | 0 | 14.094 | 16.531 | 17.719 | 17.932 | `< 3,000 ms p95` | **PASS** |
| `relay_healing_direct_upgrade` (real TCP relay + direct) | `automated-real-sockets` | 100 | 0 | 15.603 | 18.392 | 23.614 | 24.648 | `0 failures` | **PASS** |
| `hostname_churn_per_dial_dns` (`127.0.0.1` <-> `::1`, same port) | `automated-real-sockets` | 100 | 0 | 25.948 | 28.345 | 35.313 | 35.920 | `0 failures` | **PASS** |
| `offline_secret_rotation_catchup` | `automated-real-sockets` | 100 | 0 | 23.941 | 28.086 | 30.317 | 31.995 | `< 3,000 ms p95` | **PASS** |
| `overlapping_interfaces_privacy_and_stale_fencing` | `automated` | 100 | 0 | 21.017 | 25.944 | 26.706 | 28.733 | `0 failures` | **PASS** |
| `delivery_methods_paste_copy_qr_and_interactive_v1` (4 TLS frames) | `automated-real-sockets` | 100 | 0 | 16.384 | 17.429 | 18.507 | 19.182 | `0 failures` | **PASS** |
| `seeded_deadline_boundaries` (all 100 real-socket; `<`, `==`, `>`) | `automated-seeded-real-sockets` | 100 | 0 | 111.638 | 120.658 | 123.724 | 126.779 | `0 failures` | **PASS** |
| `seeded_10k_deadline_and_state_machine` (`<`, `==`, `>` virtual clock) | `automated-seeded-virtual-clock` | 10000 | 0 | 0.017 | 0.027 | 0.035 | 0.127 | `0 failures` | **PASS** |

- **Total automated trials**: `10,800` runs (`700` ordinary consecutive passes + `100` real-socket seeded boundary trials + `10,000` virtual-clock seeded boundary/state-machine trials), **`0` failures**, **`0` failing seeds**.
- **LAN rediscovery p95** (`16.916 ms` on loopback real sockets; worst `19.248 ms`) is well within the Spec #1168 provisional `< 3,000 ms` p95 budget; real Wi-Fi/mDNS network latency remains pending physical measurement (`20` trials under `#1179`).

### 5.2 Automated coverage matrix (desktop, wire, thin client, and iOS simulators)

| Verification area | Automated suites / harnesses | CI job(s) | Local outcome (`macOS aarch64`) |
| --- | --- | --- | --- |
| Wire schema, routes, fallbacks & pinned floor manifest | `shaman-pairing-wire -- check`, `check-floor`, `breaking_changes`, `floor_compatibility` | `pairing-wire`, `pairing-floor`, `check` (all 5 targets) | **PASS** |
| Exact v2 binary fixtures (TCP records `1`–`9`, dual-port `10`–`15` reader acceptance / live-writer refusal, empty TXT, 53-byte LAN instance) | `shaman-pairing-wire::binary_fixtures`, `shaman-pairing::invite_v2` | `check` (all 5 targets) | **PASS** |
| Link-local-only (authoritative empty) & VPN preservation / off-link rejection | `shaman::serving::direct_addresses`, `shaman-pairing::direct_address`, `shaman-pairing::phase_1_system` | `check` (all 5 targets) | **PASS** |
| Hostname churn, IDNA, bounded OS DNS & transient non-persistence | `shaman-pairing::hostname_dial`, `shaman-pairing::phase_1_system`, `phase_1_verification` | `check` (all 5 targets) | **PASS** |
| Relay healing & coalesced direct retry preserving in-flight relay work | `shaman-pairing::pairing_updates`, `shaman-pairing::phase_1_system`, `phase_1_verification` | `check` (all 5 targets) | **PASS** |
| Listener suspension (`Closed`) & fresh-match LAN reopening | `shaman::lan_discovery`, `shaman-pairing::pairing_updates`, `shaman-pairing::phase_1_system`, `phase_1_verification` | `check` (all 5 targets) | **PASS** |
| Native desktop discovery (`MdnsSdBackend` with `SHAMAN_REQUIRE_NATIVE_MDNS=1` hard-failing on unresolved multicast or daemon failure), overlapping subnets, per-interface privacy, wake (macOS/Linux wall-ahead + Windows QPC wall+mono jump), stale callbacks | `shaman::lan_discovery::tests::*`, `shaman-pairing::phase_1_system`, `phase_1_verification` | `check` (macOS, Linux x86_64/arm64, Windows x86_64/arm64) | **PASS** (`macOS aarch64` verified `2/2` strictly under `SHAMAN_REQUIRE_NATIVE_MDNS=1`; Linux & Windows pending CI runner run) |
| Offline secret rotation (no fingerprint fallback) & authenticated catch-up | `shaman::serving::discovery_secret`, `shaman-pairing::discovery`, `shaman-pairing::phase_1_system`, `phase_1_verification` | `check` (all 5 targets) | **PASS** |
| WSL preference & enrolment restrictions | `shaman-pairing::phase_1_system`, `shaman::wsl_helpers` | `check` (all 5 targets) | **PASS** |
| All delivery methods (paste, copy, compact QR read-back, copy-only fallback, isolated `shaman-interactive/1`) | `shaman-pairing::interactive_v1`, `shaman-tui::invite_qr`, `phase_1_verification` | `check` (all 5 targets) | **PASS** |
| Thin-client permission denial, recovery from Settings & multi-window controller | `shaman-thin-client` (`lan_discovery`), `ShamanUIUnitTests` (`LanDiscoveryTests`, `LanDiscoveryLiveCoreBridgeTests`, `InviteV2ScanningTests`) | `check` (all 5 targets) + `ios.yml` | **PASS** (`260/260` `ShamanUIUnitTests`) |
| iOS hosted Keychain (`ML-DSA-87` & `ML-DSA-65`) under production `DirectAddressPolicy::STANDARD` & `Info.plist` (`_shaman._tcp`) | `ShamanTests/PostQuantumKeychainTests`, `ShamanTests/InfoTests` | `ios.yml` (`pro`) | **PASS** (`3/3` Keychain, `4/4` Info) |
| iOS Duo pairing confirmation flow (including no-way-answered retry on shorter outer display) | `ShamanUITests/PairingTests` (`duo`) | `ios.yml` (`duo`) | **PASS** (`12/12` + `1/1` rerun after scrolling fix on `testAPairingNoWayAnsweredStaysWithTryAgain`) |
| Mac scratch-server live pairing check (`scripts/ios-pair-scratch-server.sh --test`) | `ShamanUITests/LivePairingTests` | Manual Mac loop (never CI) | **PARTIAL** — real Phase 1 cutover invite issuance, PQ mTLS pairing, listing read, and live session open/read all passed; follow-up prompt timed out at line 75 awaiting live host-provider turn completion in this scratch environment (re-run with an active signed-in host provider during `#1179`) |

---

## 6. Release size comparison (like-for-like, separate per artifact)

Machine-readable snapshots:
- Pre-Phase 1 baseline: `docs/validation/baselines/pre-phase-1-aarch64-apple-darwin.json` (`33d0338ef662`, `v0.5.15`, Rust `1.99.1`)
- Phase 1 candidate: `docs/validation/baselines/phase-1-aarch64-apple-darwin.json` (`79f4f2e2f712`, `v0.5.16`, Rust `1.99.1`)

Verified with `release_baselines size-compare ... --fail-on-budget` (exit `0`):

| Artifact | Pre-Phase 1 baseline | Phase 1 candidate | Cumulative delta | Growth target | Status |
| --- | ---: | ---: | ---: | ---: | --- |
| `shaman` (stripped, `dist`) | `66,881,024 B` (`63.783 MiB`) | `69,363,152 B` (`66.150 MiB`) | `+2,482,128 B` (`+2.367 MiB`) | `+5.0 MiB` | **within budget** |
| `shaman-relay` (stripped, `dist`) | `7,834,416 B` (`7.471 MiB`) | `7,834,416 B` (`7.471 MiB`) | `+0 B` (`+0.000 MiB`) | `+2.0 MiB` | **within budget** |
| `libshaman_thin_client.a` (iOS Rust archive, `size`) | `21,272,216 B` (`20.287 MiB`) | `22,306,312 B` (`21.273 MiB`) | `+1,034,096 B` (`+0.986 MiB`) | `+5.0 MiB` | **within budget** |
| `Shaman.app/Shaman` (linked iOS executable, `Release`) | `23,646,288 B` (`22.551 MiB`) | `24,937,360 B` (`23.782 MiB`) | `+1,291,072 B` (`+1.231 MiB`) | `+3.0 MiB` | **within budget** |

- **Duplicate dependency audit (`cargo tree --locked --duplicates`)**: `43` duplicate crate families in pre-Phase 1 baseline -> **`43` duplicate crate families** in Phase 1 candidate (**`+0` new duplicate families**). `shaman-relay` gained `0` bytes because Phase 1 keeps the relay unchanged on `unstable-2`.

---

## 7. Relay load, resource costs, and iPhone standby energy

Machine-readable snapshots:
- Pre-Phase 1 baseline: `docs/validation/baselines/pre-phase-1-relay-load-macos-arm64.json` (`b32cf0ddbd3e`, `unstable-2`)
- Phase 1 candidate: `docs/validation/baselines/phase-1-relay-load-macos-arm64.json` (`79f4f2e2f712`, `unstable-2`)

Verified with `release_baselines load-compare ... --fail-on-budget` (exit `0`):

| Metric | Pre-Phase 1 baseline | Phase 1 candidate | Delta | Target | Scope |
| --- | ---: | ---: | ---: | --- | --- |
| Active joins / configured caps | `256 / 8,192 / 256` (`0` failures) | `256 / 8,192 / 256` (`0` failures) | — | `8,192 conns, 256 joins/account` | `loopback-rehearsal (macOS aarch64)` |
| Sustained payload (`5` iterations × `128 MiB` bidirectional) | `640.0 MiB` | `640.0 MiB` | — | like-for-like | `loopback-rehearsal (macOS aarch64)` |
| Byte throughput (median; min–max) | `1,758.95 MiB/s` (`1,533.23`–`1,768.13`) | `1,706.61 MiB/s` (`1,443.42`–`1,798.64`) | `-2.98%` | `<= 10% regression` | `loopback-rehearsal (macOS aarch64)` |
| Join latency (p50 / p95 / p99 / worst) | `42.393 / 47.775 / 49.093 / 49.228 ms` | `42.122 / 48.381 / 50.473 / 51.627 ms` | `+0.606 ms p95` | tracked | `loopback-rehearsal (macOS aarch64)` |
| Memory per active join (RSS delta / `256`) | `721.2 KiB/join` (`189,071,360 B`) | `722.8 KiB/join` (`189,480,960 B`) | `+0.22%` | `<= +20%` | `loopback-rehearsal (macOS aarch64)` |
| Process peak RSS / CPU (`user / sys`) / peak FDs | `242.52 MiB` · `1,881 / 1,541 ms` · `1,053` FDs | `242.70 MiB` · `1,741 / 1,515 ms` · `1,054` FDs | — | tracked | `loopback-rehearsal (macOS aarch64)` |
| Packet throughput & CPU (Phase 3+) | `n/a` | `n/a` | `n/a` | Phase 3+ | `n/a` |
| Relay verifications (ok / shed) vs endpoint signatures | `521 / 0` vs `1,033` | `521 / 0` vs `1,033` | — | separated | `loopback-rehearsal (macOS aarch64)` |
| Linux 8,192-connection relay scale workload | `not yet performed` | `not yet performed` | — | `8,192 conns, 256 joins/account` | **pending Linux scale (`#1179`)** |
| iPhone 1 h settled-viewing standby (Wi-Fi / cellular) | `not yet performed` | `not yet performed` | — | `<= 5% extra energy, <= 100 KiB/h, 0 in background/Low Data Mode` | **pending physical iPhone (`#1179`)** |

---

## 8. Pending physical evidence & installed-build checklists (Release Hold `#1179`)

> **Missing physical evidence holds the Phase 1 release.** Complete every checklist below on installed release builds across physical machines and record anonymous observations under [`#1179`](https://github.com/jake-tucker/shaman/issues/1179) before ratifying Phase 1.

### 8.1 Missing evidence flagged explicitly

1. **Non-macOS CI runner runs & release size snapshots**: Capture CI `check` passes (including native `MdnsSdBackend` and 100-pass `phase_1_verification`) and like-for-like `release_baselines size-measure --phase phase-1 --profile dist` snapshots on `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, and `aarch64-pc-windows-msvc`.
2. **Physical iPhone installed-build pass**: Local Network permission matrix, camera QR scanning, multi-window foreground sharing, sleep/wake, VPN toggle, 20-trial physical LAN rediscovery latency (`< 3 s` p95), and 1-hour settled-viewing energy/traffic measurements (`<= 5%` extra energy, `<= 100 KiB/h`, `0 B` in background/Low Data Mode) — see also [1175-ios-lan-discovery-checklist.md](1175-ios-lan-discovery-checklist.md).
3. **Physical macOS, Linux (including headless Linux without Avahi/D-Bus), and Windows machines**: Real LAN mDNS discovery, firewall rules, permissions, custody backends (macOS Secure Enclave, Windows Software KSP/DPAPI, Linux TPM 2.0/Secret Service), Windows Modern Standby / S3 wake, and cross-platform desktop/phone pairings.
4. **Linux 8,192-connection relay scale & GA 10,000-seed network-topology simulations**: `phase_1_verification` currently executes `100` real-socket seeded boundary trials plus `10,000` deterministic virtual-clock seeded boundary/state-machine trials (covering DNS lookup timeouts, LAN TTL `<`/`==`/`>`, overlapping subnets, interface removal, wake fencing, and `DirectAddressPolicy::STANDARD`). Full Linux-scale `8,192`-connection relay concurrency (`256` joins/account) and 10,000-seed real-NAT/loss/reordering/multi-shard network simulations remain pending Linux scale verification prior to general availability (`#1179` and subsequent transport phases).
5. **Post-merge floor pin**: After the Phase 1 cutover lands on `main`, run `cargo run --locked -p shaman-pairing-wire -- pin-floor --revision <MERGED_COMMIT_SHA> --cargo-lock-sha256 <MERGED_LOCK_SHA256>` to replace `"HEAD"` in `crates/shaman-pairing-wire/pairing-floor.json`.

### 8.2 Installed-build QR scanning checklist

- [ ] **Ordinary LAN + relay v2 invite**: Issue invite in `/serve` (`q` QR view) on an `80 × 24` terminal; verify the compact QR code fits cleanly without clipping and scans on a physical iPhone camera in one pass.
- [ ] **Large / multi-address v2 invite**: Issue an invite with multiple LAN/VPN IPs, configured hostnames, and relays; verify terminal displays exact required dimensions when the terminal is smaller than the symbol, and renders scannable QR once resized.
- [ ] **Copy-only fallback**: Push an invite above QR symbol capacity; verify clear copy-only feedback with zero mangled QR output, and verify copied text matches the invite string byte-for-byte.
- [ ] **Confirmation screen review**: Verify scanned and pasted invites display the server hostname, full fingerprint, eligible direct/hostname/relay ways (zero link-local or loopback ways), and accurate disclosure/access text before pressing Pair.

### 8.3 Installed-build firewall checklist

- [ ] **macOS Application Firewall**: With macOS Firewall enabled on a signed/notarized release binary, enable serving and confirm inbound TCP pairing and multicast UDP `5353` (mDNS) work without repeated prompts across restarts.
- [ ] **Windows Defender Firewall**: On Windows 11 (x86_64 and arm64), install the signed release binary, enable serving on a Private network, confirm Windows Firewall permits the serving TCP port and mDNS UDP `5353`, and verify clean fallback to relay when inbound LAN TCP is blocked on a Public network profile.
- [ ] **Linux firewall (`ufw` / `nftables` / headless server)**: Verify serving TCP port and UDP `5353` mDNS discovery on a headless Linux host with **no** Avahi or D-Bus daemon installed; verify graceful relay fallback when LAN ports are firewalled.

### 8.4 Installed-build permissions and custody checklist

- [ ] **macOS**: Verify Local Network permission prompt (where applicable), Developer ID keychain continuity across upgrades without repeated keychain prompts, and Secure Enclave identity custody (`ML-DSA-87` / `ML-DSA-65`).
- [ ] **Windows**: Verify Windows Software KSP / DPAPI identity custody, non-admin serving and discovery operation, and clean behavior after real Modern Standby (S0ix) and S3 sleep/wake (confirming QPC wall+monotonic wake detection rotates announcements and invalidates stale LAN candidates).
- [ ] **Linux**: Verify headless operation without Avahi/D-Bus, TPM 2.0 / Secret Service identity custody, and non-root socket binding with `SO_REUSEADDR`/`SO_REUSEPORT`.
- [ ] **iOS**: Execute every item in [1175-ios-lan-discovery-checklist.md](1175-ios-lan-discovery-checklist.md) (bundle `Info.plist`, zero prompt before pairing, Allow / Deny / Settings recovery, zero background mDNS packets, noise isolation, memory-only `remotes.json`, 20-trial rediscovery latency, and 1-hour Instruments Energy + Network comparison).

### 8.5 Desktop and phone cross-platform pairing checklist

- [ ] **macOS server ↔ physical iPhone**: Pair by QR, change server Wi-Fi/DHCP IP (relay off), verify automatic LAN rediscovery (< 3 s p95 across 20 trials), verify `remotes.json` does not persist the ephemeral LAN IP, then close serving listener and confirm saved ways suspend until reopened.
- [ ] **Linux server ↔ physical iPhone**: Pair by QR/paste, verify automatic live address updates, hostname dial across DNS IP change, relay healing upgrading back to direct while a live SSE session continues, and offline secret rotation catch-up via relay.
- [ ] **Windows server ↔ physical iPhone**: Pair by QR/paste, verify LAN discovery, sleep/wake recovery, and WSL2 host-only preference on a Windows + WSL2 machine.
- [ ] **Desktop ↔ Desktop (macOS / Linux / Windows)**: Verify peer-to-server pairing, `shaman-interactive/1` opt-in delivery, explicit **Check connectivity** (passive details view with zero idle probing), and clean floor `147 -> 151` upgrade refusal + automatic trust-preserving healing without a second ceremony.

---

## 9. Failures, limitations, and maintainer decision

- **Failures observed**: None in automated Rust, wire, floor-harness, strict `SHAMAN_REQUIRE_NATIVE_MDNS=1` native discovery, or repeatable verification (`0 / 10,800` failures; `0` failing seeds). Two simulator test defects were uncovered and resolved during `#1178`:
  1. `PostQuantumKeychainTests/liveCoreExercisesConfirmPairingAndKeychainPersistenceForBothMlDsa87And65` used a synthetic `127.0.0.1` loopback invite filtered by `#648`'s `DirectAddressPolicy::STANDARD`; updated to bind an eligible non-loopback local interface address so production policy runs unmodified (`3/3` passed on Pro).
  2. `PairingTests/testAPairingNoWayAnsweredStaysWithTryAgain` failed on closed Duo because `confirm.hostname` scrolled off the top of the lazy `Form` after tapping `confirm.pair`; updated `hostname(in:)` to scroll the row into view via `shown("confirm.hostname", in: app)` (`1/1` passed on Duo).
- **Limitations / unrun environments**:
  - `scripts/ios-pair-scratch-server.sh --test` verified live Phase 1 cutover invite issuance, PQ mTLS pairing, listing read, and live session viewing, while the follow-up prompt timed out awaiting a live signed-in host provider turn on the scratch channel; re-run with an active provider during physical validation.
  - Seeded simulations executed here cover `100` real-socket seeded boundary trials (`<`, `==`, `>`) and `10,000` deterministic virtual-clock boundary/state-machine trials; Linux-hosted 10,000-seed real-NAT/loss/sharding network simulations are not yet run (required before general availability across transport phases).
  - Linux (`x86_64`, `aarch64`) and Windows (`x86_64`, `aarch64`) CI runs (including `SHAMAN_REQUIRE_NATIVE_MDNS=1`), release size snapshots, Linux 8,192-connection relay scale, and all physical installed-build checklists remain pending CI runners and `#1179`.
- **Maintainer ratification**: `NOT YET RATIFIED` (held by [`#1179`](https://github.com/jake-tucker/shaman/issues/1179); update only after physical evidence review).
