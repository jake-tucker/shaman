# Phase 3 Validation Report: HTTP/3 through WebSocket

> **Release held. Physical validation [#1202](https://github.com/jake-tucker/shaman/issues/1202) is outstanding.**
> The Windows regression sweep also has unresolved failures. Passing individual rehearsals cannot authorize deployment.
>
> [Spec #1168](https://github.com/jake-tucker/shaman/issues/1168) · [Verification matrix #1164](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110) · [Automated evidence #1201](https://github.com/jake-tucker/shaman/issues/1201)

## 1. Publication privacy checklist

- [x] Only public revisions, anonymous platform categories and aggregate measurements.
- [x] Disposable state and software identities, scripted logins and a temporary certificate authority. No production accounts or grants.
- [x] No raw logs, captures, machine names, network addresses, personal paths, payloads, stable device identifiers or proof material in the evidence.
- [x] Reviewed filenames, linked evidence and metadata. The public-safety scan includes this report and the baseline JSON.

## 2. Build and environment metadata

| Field | Observation |
| --- | --- |
| Source | Integration `a5e8a92f961756130fe7405a14d076b42882d2d0`, ownership guard `a6d7a81fa` and the verification changes alongside this report |
| Environment | Windows x86_64, Rust 1.99.1, loopback TCP, temporary SQLite stores, 2026-12-18 UTC |
| Builds | Locked release executables and workload driver, unoptimized nextest with dev debug info and incremental compilation disabled |
| Relay | Exact `unstable-3`, two independent relay processes behind one local TLS terminator, no relay UDP listener |
| Pairing | 153, floor 151 at `fbb388693`, preceding 147. No schema or floor change |

## 3. Separation of automated evidence from physical release sign-off

The release driver runs a disposable Shaman server with its direct listener disabled. It logs in through a TCP proxy against a scripted relay, restarts the relay on the same records using the production executable, authenticates a listing, enables serving, opens both a packet and a byte join, then disables serving and checks packet closure. This part uses the loopback HTTP exception.

Separately the release driver uses production endpoint dialers with a process-local test root. A TLS 1.3 terminator restricted to X25519MLKEM768 reads the full routing header, selects a shard and passes the original upgrade and WebSocket traffic to its HTTP listener. An unknown signer on the second shard cannot wait. A logged-in signer on that shard cannot join the first shard's target. No user trust store is modified. The proxy is a test deployment. Public web PKI, production identity-provider authentication, external proxy configuration and physical radios remain open.

The capacity workload exchanges sequenced opaque datagrams. The HTTP/3 tests exercise real QUIC, TLS, application streams and path validation separately. Proxy round-trip times cannot establish first useful session output or physical standby cost.

## 4. Reproducible commands (placeholders)

Run from the workspace root. Set `<RELEASE>` to the release output directory. For the capacity probe allow at least 8,192 sockets per process plus overhead and enough ephemeral ports. Omit `--capacity` for the smaller rehearsal.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo nextest run --locked --tests --no-fail-fast -j 4 -E '(package(shaman-relay) & (test(packet) | test(status) | test(anonymous))) | package(shaman-relay-protocol) | binary(strategy_suite_matrix) | (binary(h3_pairing_application) & test(packet)) | test(unstable_three) | test(packet_wait) | (package(shaman-thin-client) & test(/^recovery::/))'
cargo nextest run --locked --tests --no-fail-fast -E 'package(/^(shaman-relay|shaman-relay-protocol|shaman-relay-address|shaman-quic|shaman-pairing|shaman-thin-client)$/) | test(/relay|discovery|handoff|recovery|pairing/)'
cargo run --locked --bin shaman-pairing-wire -- check
cargo run --locked --bin shaman-pairing-wire -- check-floor
cargo nextest run --locked --test h3_pairing_application --stress-count 100 \
  --success-output immediate -E 'test(packet_pairing_enrolment_health_and_stream_handoff)'
cargo nextest run --locked --test strategy_suite_matrix --stress-count 100 \
  -E 'test(all_16_ordered_strategy_pairs)'
cargo nextest run --locked --lib --stress-count 100 --no-fail-fast -j 4 \
  -E 'package(shaman-relay) & (test(recovery_must_finish) | test(recovery_rechecks_login) | test(two_lost_legs) | test(revocation_cuts_a_lost_leg) | test(exhausted_socket_ids))'
cargo build --locked --release --bin shaman --bin shaman-relay \
  --example pairing_floor_harness --example release_baselines \
  --example phase_1_verification --example phase_2_verification
<RELEASE>/examples/pairing_floor_harness phase3 --current-bin <RELEASE>/shaman \
  --relay-bin <RELEASE>/shaman-relay --runs 100 --capacity
<RELEASE>/examples/release_baselines relay-load --phase phase-3 --out <LOAD_JSON>
<RELEASE>/examples/release_baselines load-compare <MATCHED_BASELINE> <LOAD_JSON> --fail-on-budget
<RELEASE>/examples/phase_1_verification --runs 100 --seeds 100 --sim-seeds 10000 --markdown
<RELEASE>/examples/phase_2_verification --runs 100 --seeds 100 --sim-seeds 10000 --markdown
cargo tree --locked -p shaman-relay
cargo tree --locked --duplicates
<RELEASE>/examples/release_baselines check-public-safe docs/validation/phase-3-websocket.md \
  docs/validation/baselines/phase-3-relay-load-windows-x86_64.json
```

## 5. Cross-release pairing floor compatibility matrix

Retain [Phase 2 §4–5](phase-2-direct-http3.md) for the exact floor builds and both directions. Repeat 151 ↔ candidate enrolment, omission and unknown kinds, health, updates, listing, session SSE, prompt and intervention. Separately verify refusal then healing with 147, retaining original grants and revocations. The compiled cross-release matrix is pending on this candidate. The relay's independent exact-match break is exercised in `relay_control::wire` in both directions before identity processing. The server upgrade integration test preserves logins and enrols over two packet joins.

## 6. Automated scenarios, reliability counts, markers and distributions

| Check | What the assertion observes |
| --- | --- |
| `strategy_suite_matrix` | 16 ordered identity pairs × AES-256-GCM and ChaCha20-Poly1305 on each of direct and two-WebSocket carriers. Cold handshakes and completed peer evidence on real sockets. |
| `packet_pairing_enrolment_health_and_stream_handoff` | Shared admission overload, wrong role and pin, enrolment, compatible health, TCP and packet selection. Post distinct title changes at relay promotion, fresh relay proof and direct return. Read each marker on the original SSE body and check the same stream and stable connection IDs. Retire direct again, drain a burst and check the grant stream. |
| `packet_replacement`, `packet_viewing` | Both proven legs replaced, stale generation fenced, no spare, standby sharing, background and wake, both Wi-Fi routes lost, surviving publisher and in-flight action. |
| `packet::tests`, `relay_control` | Fresh single-use claims, two racing owners, login loss between proof and commit, lapse, revocation, restart, shutdown, bounded queues, slow readers, cancellation, malformed packets and bad proofs. Exhausted socket IDs and generations cannot wrap. |
| `connection_recovery`, thin-client `recovery` | Low Data Mode suppresses speculative work. Fence stale publishers, replace a vanished feed, and never automatically replay a lost prompt, approval or enrolment commit. |

The proxy closes the joining tunnel without a protocol close. Each time, require the previous writer to refuse sends, a fresh proof with the same association, a greater generation and a rotated credential, and a new request and reply. Independent injected-time tests cover strict expiry before, at and after the deadline, including a proof begun before expiry. The default 15 s grace is independent of idle keepalives. Explicit cuts have no grace.

Formatting, locked all-target Clippy with warnings denied, the unchanged pairing schema and floor manifest checks passed. The focused nextest selection passed 117/117, including both exhaustion checks, separate control-loss and deadline tests, both identity matrices and the same-stream handoff. The Windows named-pipe test denied a different SID. Local status reported live traffic without attribution and disappeared on shutdown.

The five relay stress tests passed 100/100 iterations each. They exercise 14,999/15,000/15,001 ms on the injected clock, concurrent claimants, login freshness at commit, revocation and socket ID exhaustion. The reduced CI workload (`phase3 --runs 2` without listener saturation) also passed locally on a debug build.

Both ordered-pair matrices passed 100/100 runs. The nextest-built `strategy_suite_matrix` executable ran with `all_16_ordered_strategy_pairs --test-threads=1` in three concurrent processes, giving 3,200 pair/suite cases per carrier.

### 6.1 Useful output and controls

100/100 consecutive passes in isolated processes, five at a time, invoking the nextest-built `h3_pairing_application` executable with `--exact packet_application::packet_pairing_enrolment_health_and_stream_handoff --nocapture`. The stress command above repeats the same test serially. Times below are milliseconds, nearest rank. Timers start at silent direct loss, proxy interruption (including the injected gate) or direct availability. Each control measurement ends on a successful title response. Output ends when the matching title is read on the original subscription, which can already have buffered it. All 300 checkpoints retained both markers.

| Checkpoint | p50 | p95 | p99 | Worst |
| --- | ---: | ---: | ---: | ---: |
| Direct → relay, control | 207.636 | 225.987 | 238.656 | 238.682 |
| Direct → relay, output | 207.659 | 225.999 | 238.680 | 238.698 |
| Relay recovery, control | 234.587 | 398.950 | 438.869 | 441.329 |
| Relay recovery, output | 234.598 | 398.959 | 438.880 | 441.342 |
| Return direct, control | 31.038 | 46.471 | 47.248 | 47.311 |
| Return direct, output | 31.048 | 46.477 | 47.255 | 47.333 |

### 6.2 Earlier guarantees

Phase 1 passed seven scenarios × 100 runs, 100 real-socket deadline seeds and 10,000 virtual-clock seeds. LAN rediscovery p95 was 18.339 ms. Native cross-platform multicast and physical discovery are separate obligations.

Phase 2 passed seven scenarios × 100 runs and all 10,000 virtual-clock seeds. Single-publisher recovery with a fresh snapshot, including a lower revision after restart, measured 30.202 ms p95. All 100 resource recovery checks passed. The first seeded real-socket run failed 1/100 at seed 86. The blocked-UDP case returned no fallback carrier under the harness's 45 ms attempt budget. An unchanged full rerun passed, including 100/100 real-socket seeds. Retain seed 86 for investigation.

## 7. Release size comparison

The Windows release executables measured 144,642,560 B for Shaman and 14,353,408 B for the relay. These are file lengths before any separate stripping step. The relay dependency tree contained no `noq`, `shaman-quic` or `h3`. Duplicate families include base64, bitflags, digest and crypto-common. No dependency, feature declaration or lockfile changed.

Use the [Phase 2 size commands](phase-2-direct-http3.md) with `--phase phase-3`, matching target, stripping, profile and features. Compare against both Phase 2 and pre-Phase 1. Growth targets are 5 MiB for Shaman, 2 MiB for the relay, 5 MiB for the iOS Rust archive and 3 MiB for the linked app. Matched comparisons and the iOS build are outstanding.

## 8. Relay load, resource costs and iPhone standby energy

### 8.1 Release processes through TLS termination

The primary shard held **255 idle packet associations plus one independent byte join** under one account. Request 257 was refused at the account cap before another reach. The 16 pending requests per destination and 64 active plus 64 waiting proof limits stayed at their defaults. On the other shard, one proven wait plus 8,192 direct TCP connects in waves of 64 produced exactly one shed connection at the default 8,192 limit. At that point the second process reported 43,032,576 B resident and 8,612 handles. This tests raw listener pressure separately from authenticated load.

| Measurement | Count | p50 ms | p95 ms | p99 ms | Worst ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Proxy cut through fresh proof and both packet directions | 100 | 2.540 | 3.467 | 12.390 | 13.499 |
| Additional two-leg openings with preceding joins held | 254 | 5.022 | 16.333 | 22.020 | 29.625 |

- The primary process went from 12,566,528 B and 162 handles to 93,790,208 B and 695 handles at capacity. After forwarding it reported 96,038,912 B and 737 handles. CPU rose from 468 to 4,187 ms during transfer.
- All 255 pairs started sending together, each with 100 sequenced 1,200-byte round trips. The byte stream delivered its separate sentinel. 61,200,000 packet bytes traversed in 1.251953 s (**46.62 MiB/s**). No missing or out-of-order marker was observed. Each pair had one round trip outstanding. This is application goodput, excluding headers and recovery probes.
- 615/615 primary verifications succeeded, 60.201 ms total, 0.208 ms maximum, peak one active, zero queued, zero queue delay, zero invalid, shed or timed out. The endpoints signed one opening proof per successful verification. The serialized opening workload does not saturate verification. The separate bounded-verifier and slow-consumer tests exercise shedding, expired datagram drops and control progress.
- Concurrent withdrawal returned all 65,536 log slots and left zero active or pending joins. The default log contained 255 packet summaries and one byte summary. The driver checks a closed field list at both levels. Completion categories were 255 interrupted and one transport end following teardown. The traffic counters included the 100 recovery probes and four byte-stream bytes. A separate SQLite observer saw no change in `PRAGMA data_version` from before the waits through capacity and release. Reopening retained one account and two logins. The restart test separately rejects the old wait and recovery credential.

Idle packet associations measure reserved capacity. Validated standby sharing, last-viewer release, simultaneous path changes and suppressed probes require the independent application tests. Physical standby energy, radio wakeups and hour-long Wi-Fi and cellular traffic remain unmeasured.

### 8.2 Separate byte rehearsal

The [Windows release baseline](baselines/phase-3-relay-load-windows-x86_64.json) used four serving endpoints and 256 simultaneous authenticated byte joins, zero opening failures, five 128 MiB bidirectional rounds. Median throughput was **1,084.17 MiB/s** (773.67–1,130.95), with 752,752 B additional RSS per join, 1,369 handles, 3,562.50 ms user and 4,359.38 ms system CPU, 1,033 endpoint signatures and 521 successful relay verifications without shedding. This process includes both endpoints and the relay. The packet run samples the relay process alone. Other test processes were active on the host. Repeat on an isolated matched host to judge the ≤20% memory and ≤10% byte-throughput regression budgets. Earlier macOS arm64 baselines cannot settle a Windows comparison.

## 9. Native signer physical checks

Repeat [Phase 2 §9](phase-2-direct-http3.md) for installed builds with each supported custody strategy. During queued and cancelled inbound accepts, interrupt each leg separately. Verify fresh signatures, progress of unrelated streams and timers and bounded proof workers. Report signer wait and operation time separately from relay verification. All physical rows remain unperformed.

## 10. Pending physical evidence and installed-build checklist (#1202)

1. Use consenting machines, isolated channels, ordinary grants and real authentication. Keep the experimental deployment separate. Record anonymous build, OS, custody, network and proxy categories. Stage all shards first, then matching servers and phones. Check both old/new refusals, existing logins, grants, pair-back and removals. On failure stop and repair forward without resetting trust.
2. Terminate public HTTPS with TLS 1.3 and the hybrid group only. Disable relay UDP. Forward the full fingerprint and upgrade headers to the account shard. Exercise buffers, slow readers, short idle timeouts, keepalives, saturation and admission refusal. Verify byte and packet joins independently. Check anonymous completion counts, operator-only local status, denial from another user and absence of public metrics.
3. Repeat each principal handoff at least 20 times on desktop and phone. Stream numbered updates across direct → WebSocket → direct. Disable each control socket, expire the credential, remove a login, revoke a peer and stop serving separately. Check unchanged connection, stream and publisher markers on a permitted survivor. Record missing, reordered or duplicate events and control success separately from first useful output.
4. Lose both Wi-Fi routes and resume on cellular. Exclude time offline from reconnect latency. Require one replacement publisher and a fresh visible snapshot even at a lower revision. Verify committed work exactly once, uncertain actions left for user decision and no automatic replay. Report failures and p50/p95/p99/worst where supported. Investigate p95 ≥500 ms on backup, ≥1 s returning direct or ≥3 s for restoration, fresh snapshot or LAN rediscovery.
5. On physical iPhones pair settled hour-long runs with standby on and off on Wi-Fi and cellular separately. Keep foreground content and radio conditions comparable. Add and remove windows, lock, background, wake and toggle Low Data Mode. Record wakeups, energy, bytes per connection and last-viewer release. Targets are ≤5% additional energy, ≤100 KiB/h additional traffic and zero background or constrained standby traffic.
6. Keep raw observations private. Publish only anonymous counts and distributions, missed budgets, investigations and the maintainer decision. Mark each unperformed or unavailable row explicitly.

## 11. Failures, limitations and maintainer decision

The initial Windows sweep at the integration revision passed 2,187 of 2,198 selected tests, with 11 failures. Repeated the failing tests directly by exact name on the original test executables and compared with rebuilt executables. No retries are counted as consecutive passes.

| Scenario | Original reruns passed | Rebuilt reruns passed |
| --- | ---: | ---: |
| Broker reports uncertainty after remote removal | 0/5 | 0/5 |
| Broker distinguishes an incompatible remote from an unreachable one | 0/5 | 0/5 |
| In-flight action on surviving standby | 5/5 | 5/5 |
| Multipath generation supersession without credit | 2/5 | 4/5 |
| Reordered remote status and sole suspect survivor | 3/5 | 3/5 |
| Membership recheck after restart | 3/5 | 5/5 |
| Thin-client visual permission | 1/1 | 1/1 |
| Unknown tree change | 0/1 | 1/1 |
| New session across protocol gap | 0/1 | 0/1 |
| Older server update guidance | 1/1 | 1/1 |
| CLI update staging (included by the broad handoff filter) | No separate repeat | 0/1 |

Investigate the broker's lost-answer wording, compatibility listings and path timing before sign-off. A retry passing does not resolve an intermittent failure. No changes to the broker, update system, compatibility policy or path-selection thresholds were made here.

Repeat the full matrix on all five desktop CI targets, native discovery, Linux sharding, Mac scratch server and affected simulator lifecycle and multi-window suites. Retain failing seeds privately. Require 100 consecutive passes per ordinary scenario and 10,000 seeded simulations before general availability. Physical validation and explicit maintainer ratification remain outstanding. No release approval or relay protocol freeze is implied.
