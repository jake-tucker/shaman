# Phase 4 Validation Report: UDP and traversal

> **Release held.** Silent loss missed the provisional latency target. Windows regressions and a lossy-network timeout remain open. Physical evidence and maintainer ratification belong to [#1210](https://github.com/jake-tucker/shaman/issues/1210).
>
> [Spec #1168](https://github.com/jake-tucker/shaman/issues/1168) · [Verification matrix #1164](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110) · [Automated evidence #1209](https://github.com/jake-tucker/shaman/issues/1209)

## 1. Publication privacy checklist

- [x] Public revisions, synthetic fixtures and aggregate counts or times only.
- [x] Disposable databases, software signers, scripted accounts and temporary TLS roots. No external discovery or identity provider.
- [x] No raw logs, traces, payloads, addresses, personal paths, fingerprints, credentials or device identifiers in the evidence.
- [x] Report and both load snapshots included in the public-safety check. Wire references point to the existing synthetic test corpus.

## 2. Build and environment metadata

| Field | Observation |
| --- | --- |
| Source | Phase 4 integration `6fff967b3` plus the verification changes alongside this report. Phase 3 `fc865a46d` has the same shipping sources as `f85b1d8b8`. |
| Platform | Windows x86_64, Rust 1.99.1, 2026-12-18 and 2026-12-19 UTC. Linux 6.18 under WSL 2 for packet forwarding. |
| Profiles | Locked release binaries and examples. Unoptimized nextest binaries with incremental compilation and dev debug info disabled. |
| Protocol | Exact `unstable-3`, optional format 1. Pairing 154, floor 151. No change to either wire in this verification. |

## 3. Separation of automated evidence from physical release sign-off

The [Linux lab](../../scripts/phase-4-nat.py) creates a router, two clients and a reflector in anonymous network namespaces. Each client has its own veth link and default route. One router implements the two translation policies using nftables and conntrack. Hairpin cases share a public alias. The process releases the interfaces, routes and rules on exit.

The standalone run checks the observed source at two destinations, unsolicited traffic from a third port, full-sized UDP delivery and a request and reply on the TCP connection opened before impairment. The separate [application test](../../crates/shaman-quic/tests/common/packet_application.rs) runs the production probe, QUIC and HTTP/3 implementations. Two loopback aliases represent the reflected tuples. A [pipe bridge](../../crates/shaman-quic/tests/common/nat_lab.rs) carries datagrams to and from Linux sockets. Only datagrams arriving through the namespace network from the expected tuple reach the opposite alias. The relay stays on loopback during traversal. A separate relay MTU case maps the UDP listener through the same bridge. The authenticated reflection tests run separately. No public DNS, physical router, radio or production proxy is involved.

## 4. Reproducible commands (placeholders)

From the root, use fresh locked checkouts. Append the executable suffix where required. Build the Phase 3 programs at `fc865a46d` in a separate target directory. Follow [Phase 3 §4](phase-3-websocket.md#4-reproducible-commands-placeholders) for both pinned floor builds and the preceding relay helper. Allow at least 8,192 sockets plus overhead per process. Omit `--capacity` for the reduced listener check. Use Linux with Python 3.12, unprivileged user namespaces, iproute2, nftables, conntrack and netem, or install these inside the default WSL distribution.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo run --locked --bin shaman-pairing-wire -- check
cargo run --locked --bin shaman-pairing-wire -- check-floor
cargo nextest run --locked --tests --no-fail-fast -j 4 -E 'package(/^(shaman-relay|shaman-relay-protocol|shaman-relay-address|shaman-quic|shaman-pairing|shaman-thin-client)$/) | test(/relay|discovery|handoff|recovery|pairing/)'
cargo nextest run --locked --test h3_pairing_application --test strategy_suite_matrix --test relay_control --no-fail-fast -j 4
cargo nextest run --locked --lib --success-output immediate -E 'test(seeded_nat_delivery) | (package(shaman-relay) & test(udp_))'
cargo nextest run --locked --test strategy_suite_matrix --stress-count 100 -E 'test(ordered)'
cargo nextest run --locked --test h3_pairing_application --stress-count 100 --success-output immediate -E 'test(packet_pairing_enrolment_health_and_stream_handoff) | test(udp_and_framed)'
# Standalone packet checks from a Linux shell
unshare -Urn python3 scripts/phase-4-nat.py
unshare -Urn python3 scripts/phase-4-nat.py --port-mapping
for case in independent mapping blocked; do
  unshare -Urn python3 scripts/phase-4-nat.py --report "$case"
done
# From the checkout on Linux or Windows
cargo nextest run --locked --test h3_pairing_application --run-ignored only --success-output immediate -j 1 -E 'test(linux_nat)'
cargo build --locked --release --bin shaman --bin shaman-relay \
  --example pairing_floor_harness --example release_baselines \
  --example phase_1_verification --example phase_2_verification
<RELEASE>/examples/pairing_floor_harness run --old-bin <FLOOR151>/shaman \
  --current-bin <RELEASE>/shaman --preceding-bin <FLOOR147>/shaman \
  --preceding-relay-bin <FLOOR147>/preceding_relay --json
<RELEASE>/examples/pairing_floor_harness phase3 --current-bin <RELEASE>/shaman \
  --relay-bin <RELEASE>/shaman-relay --runs 100 --capacity
<RELEASE>/examples/pairing_floor_harness phase4 --current-bin <RELEASE>/shaman \
  --relay-bin <RELEASE>/shaman-relay --runs 100 --capacity \
  --previous-bin <PHASE3>/shaman --previous-relay-bin <PHASE3>/shaman-relay
<RELEASE>/examples/phase_1_verification --runs 100 --seeds 100 --sim-seeds 10000 --markdown
<RELEASE>/examples/phase_2_verification --runs 100 --seeds 100 --sim-seeds 10000 --markdown
# One checkout and workload at a time with builds and tests stopped.
# Stage each pair of executables in target/<HOST>/release in its checkout.
<PHASE3>/examples/release_baselines relay-load --phase phase-3 --out <LOAD3>
<PHASE3>/examples/release_baselines size-measure --phase phase-3 --profile release --skip-build --out <SIZE3>
<RELEASE>/examples/release_baselines relay-load --phase phase-4 --out <LOAD4>
<RELEASE>/examples/release_baselines size-measure --phase phase-4 --profile release --skip-build --out <SIZE4>
<RELEASE>/examples/release_baselines size-compare <SIZE3> <SIZE4> --fail-on-budget
<RELEASE>/examples/release_baselines load-compare <LOAD3> <LOAD4> --fail-on-budget
cargo tree --locked -p shaman-relay
cargo tree --locked --duplicates
<RELEASE>/examples/release_baselines check-public-safe docs/validation/phase-4-udp-traversal.md docs/validation/baselines/*.json
```

## 5. Cross-release pairing floor compatibility matrix

Reused locally compiled [manifest](../../crates/shaman-pairing-wire/pairing-floor.json) binaries. The harness checks the package and protocol metadata before testing. Both 151 (`fbb388693`) → 154 and 154 → 151 passed in 1,895 and 1,958 ms respectively. Enrolment, unknown and omitted fields, authenticated health, grants, listing, session events, prompt and intervention used the actual executables. The preceding 147 endpoint (`33d0338ef`) and its own relay helper passed both refusal and healing orders in 4,695 and 4,581 ms. Existing pins, logins, grants, removals and pair-back survived. The schema and floor checks passed.

The Phase 4 driver exercises both 153 ↔ 154 peer/server directions. It runs the older server through the new relay and the new server through the old relay, including HTTP/3 packet enrolment and HTTP/2 health. Both use the loopback HTTP exception. Separately a Phase 3 relay behind the TLS terminator received a nonempty offer from the new dialer. The leg stayed framed and carried a round trip. The new relay then opened the same database at the same public address and accepted the same signers without new logins. The reduced two-run exercise passed. Two full attempts timed out at direct health for the Phase 3 server after both relay health checks succeeded. The reduced current-only command also timed out once at direct health. Repeating both commands on the final build passed, including all eight backup promotions per configuration.

## 6. Automated scenarios, reliability counts, markers and distributions

### 6.1 Linux and seeded delivery

12/12 standalone cases retained the original TCP stream. All 12 application cases passed in 52.643 s. The first eleven require a title change and returned event on the original connection and SSE stream. Each time is one observation. Direct timing includes traversal and bilateral validation. Fallback timing starts at a new control request after the probe consumer exits. The test also requires a successful change during the attempt. The final row uses a separate live grant subscription. Its timer includes Linux setup, port replacement, size-check retries and fallback through the grant update and eight concurrent health checks.

| Linux case | Result | Control / useful output (ms) |
| --- | --- | ---: |
| Independent mapping and filtering | Direct | 32.199 / 32.212 |
| Destination-dependent filtering | Direct | 260.595 / 260.606 |
| Destination-dependent mapping | Relay | 1.484 / 1.500 |
| Both destination-dependent | Relay | 1.405 / 1.418 |
| Hairpin enabled | Direct | 7.595 / 7.605 |
| Hairpin disabled | Relay | 1.384 / 1.393 |
| Expired binding, fresh outbound mapping | Direct | 320.637 / 320.650 |
| Port rebinding | Relay | 1.453 / 1.467 |
| One-way loss | Relay | 1.471 / 1.486 |
| Direct QUIC, asymmetric MTU 1,220 | Relay | 1.927 / 1.936 |
| 10 ms delay, 10% loss, 50% reordering on one egress | Direct | 337.577 / 337.592 |
| Relay UDP, asymmetric MTU 1,250 | Serving leg framed, caller UDP | 1,781.624 / 1,781.032 |

The earlier 1,250-byte route admitted direct QUIC. In the revised lab, the 1,220-byte route passes short probes and drops the 1,200-byte direct datagram (1,228 IP bytes). The 1,250-byte route passes 1,200 bytes and drops the relay's 1,232-byte size-check response (1,260 IP bytes). Both standalone cases require the full payload in reverse and a request and response on the original TCP stream. Both application cases require a rise in the isolated router's fragmentation failure counter and the expected dropped payload length. The [relay case](../../crates/shaman-quic/tests/common/packet_udp.rs) also checks the original connection, one live association, the changed grant and data counters on both legs.

The initial mapping fixture allowed the reverse flow to allocate a mapping first. Two runs promoted direct. The fixture now allocates and verifies the destination-specific mapping before bridging. With that correction one run delivered all ten handoff markers but timed out after promotion and disabling advertising in the netem case. A same-build repeat passed all ten in 63.92 s. Negative cases inject a 400 ms probe window. Netem loss is stochastic. Keep the later timeout open.

The Rust test ran 5,000 deterministic schedules per family through real shared sockets and the probe state machines with virtual time. Seeds 0–4,999 per family vary filtering, shared-address forwarding, source remapping, one-way and random drops, delay, reordering, duplication and arrival one nanosecond either side of expiry or exactly at expiry. All 10,000 schedules matched the acceptance predicate. The simulation refreshes the mapping on each outbound probe. Half the schedules use an independent 300–599 ms idle limit. In 228 schedules the binding expired before an otherwise valid reply arrived within the probe window.

Of 882 authenticated hints, 256 failed the outbound size check and 230 failed the return size check. The simulator budgets 28 bytes of IPv4 or 48 bytes of IPv6 and UDP headers, admits a 1,200-byte marker at the exact threshold and drops it one byte below. It sends permitted markers through the shared sockets. Only 396 schedules delivered the full size in both directions. For all 9,604 failures, a distinct request and response crossed the same real WebSocket relay association opened before the first seed. This checks fallback availability. The Linux application test separately checks the HTTP/3 stream and route selection.

### 6.2 Earlier guarantees

Both earlier release drivers passed seven scenarios × 100, 100 socket seeds and 10,000 simulation seeds each. LAN rediscovery p95 was 23.339 ms. Single-publisher restoration p95 was 29.693 ms with 100/100 resource checks, 400 frames and zero marker violations. This run does not settle the intermittent deadline misses in the [earlier report](phase-3-websocket.md).

The TCP-only release workload passed 100 caller and 100 serving cuts. Fresh proof through round trip p95 was 13.193 and 3.390 ms. Eight independent connections promoted together after 24 standby challenges and responses, with health p95 of 1.380 ms. All 255 packet pairs completed 100 bidirectional exchanges alongside an independent byte join, 61,200,000 useful bytes in 1.278750 s.

### 6.3 Proof matrix

The [strategy matrix](../../crates/shaman-quic/tests/strategy_suite_matrix.rs) exercises 16 ordered identity pairs × two negotiated suites on ordinary direct, shared direct, two framed legs, either mixed direction and two UDP legs. Each of the 192 cases checks cold TLS 1.3 handshake facts including group, proof, role, leaf, token and pin, matching exporters and application echo.

In 100 initial invocations with four processes in parallel, all direct and framed matrices passed. Five mixed/UDP invocations timed out waiting for the server task after the client received the echo. The same wait timed out in one of twelve runs of the unchanged integration build. The harness now waits for acknowledgment of all stream data before closing. A UDP connection close can itself be lost.

After this change all 100 invocations of the four matrix tests passed, eight processes at a time with `ordered --test-threads=1`. That covers 19,200 pair/suite/carrier cases.

### 6.4 Same-stream markers

The nextest-built application executable ran 100 times, five processes at a time, with `packet_pairing_enrolment_health_and_stream_handoff udp_and_framed --test-threads=1 --nocapture`. Nearest-rank milliseconds below include every observed checkpoint. These are development test binaries under concurrent load. Release timings are separate in §8.

The first test posts distinct titles, checks the response, reads each marker on the original SSE body and compares stream and connection IDs. 99/100 completed. One run timed out between relay and punched-direct checkpoints. An earlier 100-run sweep before the lab adapter also passed 99/100, timing out after the login marker. Twelve runs on the unchanged integration build passed. The final burst checks the last title on the original stream. It cannot establish the absence of all intermediate duplicates.

| Checkpoint | n | p50 | p95 | p99 | Worst |
| --- | ---: | ---: | ---: | ---: | ---: |
| Direct loss → relay control | 100 | 207.433 | 224.786 | 240.857 | 255.660 |
| Direct loss → relay output | 100 | 207.447 | 224.822 | 240.870 | 255.671 |
| Reproved relay control | 100 | 233.577 | 409.736 | 428.471 | 442.326 |
| Reproved relay output | 100 | 233.592 | 409.746 | 428.483 | 442.332 |
| Return direct control | 100 | 30.721 | 46.739 | 47.164 | 47.408 |
| Return direct output | 100 | 30.731 | 46.749 | 47.173 | 47.419 |
| Punched direct control | 99 | 15.611 | 62.077 | 63.321 | 63.321 |
| Punched direct output | 99 | 15.621 | 62.088 | 63.333 | 63.333 |
| Advertising off, output | 99 | 1.092 | 1.463 | 1.567 | 1.567 |
| Login withdrawn, output | 99 | 1.358 | 1.767 | 2.383 | 2.383 |

The second test keeps a single grant subscription, one connection and one association, checks alternating capabilities and counts data sent and received on each UDP leg. All 100 completed. After adding an in-flight check, reran `udp_and_framed --nocapture` 100 times, up to five concurrently. All 100 completed. The table uses that last series.

The timer starts just before the impairment or negotiated change. For the first seven transitions the fixture waits for retirement or selection before requesting the update and eight simultaneous health checks. Control ends when all eight complete. Output ends on receiving the grant update. In the final case the caller loses outbound UDP while one health request and a serving-side update start immediately. The reverse path still delivers data.

| Checkpoint | p50 | p95 | p99 | Worst |
| --- | ---: | ---: | ---: | ---: |
| Caller silent, control | 1,006.194 | 1,050.800 | 1,198.981 | 1,207.503 |
| Caller silent, output | 1,004.453 | 1,024.612 | 1,199.019 | 1,207.456 |
| Serving withdrawal, control | 10.579 | 19.723 | 28.696 | 131.040 |
| Serving withdrawal, output | 9.533 | 19.037 | 28.370 | 129.826 |
| Caller restored, output | 8.650 | 22.562 | 25.980 | 28.689 |
| Serving restored, output | 10.192 | 21.969 | 24.139 | 41.050 |
| Both replaced, output | 10.170 | 22.992 | 117.395 | 216.065 |
| Serving return too small, control | 1,011.918 | 1,060.493 | 1,200.206 | 1,227.990 |
| Serving return too small, output | 1,008.930 | 1,024.055 | 1,191.262 | 1,227.898 |
| In-flight outbound loss, control | 1,396.843 | 1,862.009 | 1,948.622 | 1,952.779 |
| In-flight outbound loss, output | 9.483 | 17.306 | 24.885 | 53.262 |

**Silent retirement missed 500 ms.** The socket driver checks every 500 ms and retires an established leg at the next tick after an unanswered check. The test injects a 400 ms size recheck interval, so each maintenance round also checks size. Production size rechecks can be further apart. The in-flight case shows why a fast update alone is insufficient evidence of control progress. Investigate detection, retransmission, the per-grant echo limit and idle traffic together before changing timers or ratifying latency.

## 7. Release size comparison

The Windows release comparison passed. Shaman grew from 145,206,272 to 145,912,320 bytes (+0.673 MiB) and the relay from 14,353,408 to 14,458,880 bytes (+0.101 MiB). These are executable file lengths without an additional stripping pass. Both snapshots had 51 duplicate dependency families. The relay tree contained no inner QUIC or HTTP/3 library. Only tests need the additional Tokio process and I/O features. No lockfile change.

Repeat with matching stripped distribution builds and the pre-Phase 1 revision. Targets are 5 MiB for Shaman and the iOS Rust archive, 2 MiB for the relay and 3 MiB for the linked iOS executable. Cumulative and iOS growth remain open.

## 8. Relay load, resource costs and iPhone standby energy

### 8.1 Quiet release comparison

The [matched Phase 3](baselines/phase-3-matched-udp-windows-x86_64.json) and [Phase 4](baselines/phase-4-relay-load-windows-x86_64.json) byte runs used the same host with process checks before, between and after them. Four serving endpoints, 256 active joins, zero opening failures and five 128 MiB rounds per build. Median throughput increased from 1,096.31 to 1,113.38 MiB/s (+1.56%). Memory per join fell 0.99% to 744,928 bytes. Both budgets passed (10% throughput, 20% memory). The candidate used 1,384 handles at peak, 3,125 ms user CPU and 3,234.38 ms system CPU. All 521 verifications succeeded with no shedding, with 1,033 signatures at the endpoints. This includes both ends and the relay. See §10 for the open energy work.

### 8.2 Mixed release workload

The [Phase 4 driver](../../examples/support/phase_4_verification.rs) reuses the [two-shard TLS proxy](../../examples/support/phase_3_verification.rs). The full run with live rekey passed both endpoint directions and the previous-relay check. The three groups of eight promoted backups had health p95 of 1.421, 1.311 and 1.289 ms. With one verifier, 48/48 proofs passed, peak queue 41, maximum wait 4.376 ms and maximum verification 0.307 ms. The wrong shard acquired no association.

| Operation (ms) | n | p50 | p95 | p99 | Worst |
| --- | ---: | ---: | ---: | ---: | ---: |
| Caller tunnel cut through reproof and round trip | 100 | 2.375 | 2.928 | 3.196 | 3.357 |
| Serving tunnel cut through reproof and round trip | 100 | 2.406 | 3.012 | 3.696 | 16.839 |
| Additional joins from start of each batch of up to 16 | 254 | 34.437 | 45.768 | 46.324 | 46.336 |
| Concurrent withdrawal through framed round trip | 255 | 21.910 | 22.985 | 23.629 | 23.963 |

At the account limit, one byte join and 255 packet associations were live. Join 257 was refused. Initially 64 pairs requested both UDP legs, 64 caller only, 64 serving only and 63 framed only. The driver cut both tunnels on the first pair together during traffic. Both stale senders failed. Both fresh credentials advanced one generation on the original association. Its first round trip completed in 4.581 ms and the independent four-byte marker arrived in 0.506 ms.

**Live rekey under load.** At the first scheduled exchange on a caller-only UDP pair, the test port held a newly sealed one-byte marker. A [test-only clock input](../../crates/shaman-pairing/src/relay/packet/udp.rs) advanced just that endpoint's rotation poll to one second before grant expiry. The normal driver sent `Rekey` over the live tunnel to the release relay. Serial 1 advanced to 2 on the same association and generation, with the recovery credential unchanged. The [control state machine](../../crates/shaman-relay-protocol/src/v3/formats.rs) requires the next serial and rejects reuse of either directional key.

After full-size validation of the new grant, the harness sent the held datagram from the original socket. It had never reached the relay before rotation. The receiving leg saw only numbered workload markers through withdrawal. The observer required fresh UDP data on both send and receive. Rotation through the next completed round trip took 1.639 ms in the full run and 2.623 ms in the two-round smoke run. These are individual observations. The other pairs continued their scheduled exchanges.

Each pair sent 100 numbered 1,200-byte packets each way. The 254 background pairs staggered exchanges on a 100 ms schedule and repeated a missing direction after 60 ms, up to 40 attempts. The run delivered 61,200,000 useful bytes in 10.013281 s (5.83 MiB/s, paced). There were 1,176 repeat timers and 1,436 relay UDP drops counted since startup. These counts need not match. The relay also handles probes and the driver ignores late duplicates.

**UDP did not persist under this load.** At 150 ms, the last ingress was UDP for 117 caller and 110 serving legs. At completion both counts were zero. Two earlier runs delivered every marker but failed the original end-of-run UDP assertion, also with zero on both sides (811 and 1,168 repeat timers, 1,021 and 1,429 drops). The driver now requires UDP ingress on each side during transfer, records the final mix separately and requires fresh validation. After explicit withdrawal, all 255 framed exchanges passed. The recovered pair then passed framed, caller-only, both UDP, serving-only and framed again while still at capacity. The short two-round repeat ended at 125 and 125. These are last-ingress observations. They establish fallback and re-entry, leaving sustained UDP performance and the cause of retirement open.

Relay samples at idle, full and after traffic were 12,664,832 / 98,541,568 / 100,089,856 resident bytes, 163 / 721 / 739 handles and 15 / 875 / 4,546 cumulative CPU ms. At full occupancy 715/715 proofs had succeeded. Release left zero active and pending joins, with 256 completion records and no log failure. The other shard shed one connection at 8,192 sockets, using 42,889,216 resident bytes and 8,612 handles.

## 9. Maintainer review package and signer checks

Start from the [current wire contract](../../crates/shaman-relay-protocol/unstable-3.md) and [dependency patch register](../quic-dependency-patches.md). Run `cargo nextest run --locked --test relay_control` and the relay and protocol unit tests in §4. No deployed key or packet capture is needed.

| Review surface | Reproduce and inspect |
| --- | --- |
| Exact directions and proofs | [Endpoint frames](../../crates/shaman-relay-protocol/tests/fixtures/server.jsonl), [relay frames](../../crates/shaman-relay-protocol/tests/fixtures/relay.jsonl), [proofs](../../crates/shaman-relay-protocol/tests/fixtures/proofs.jsonl) and [wire checks](../../crates/shaman-relay-protocol/tests/relay_control/wire.rs). Require wrong-protocol refusal in both directions before identity handling. |
| UDP format 1 | [Independent vectors](../../crates/shaman-relay-protocol/tests/fixtures/udp.txt) checked by `independent_grant_and_envelope_vectors`. Inspect the 16-byte header, direction and purpose binding, nonce and 16-byte tag. Confirm 1,200 inner bytes fit 1,232 outer bytes and echo never grants inner credit. |
| Rotation and replay | [Protocol tests](../../crates/shaman-relay-protocol/tests/relay_control/udp.rs) cover reordered and duplicate packets, withdrawal from either side, stale sends, key rotation, expiry and failed opens. The alternating test rotates 100 times with 64 queued packets per direction, checks 12,800 stale writes are fenced and 6,400 markers progress via the surviving leg and fresh keys. This load is at the codec level. |
| Live ownership | [Relay tests](../../crates/shaman-relay/src/packet/tests.rs) drive the real listener to rotation at the failed-open margin, revalidate size and reject the previous generation. Check the wrong shard, racing claimants, stale credentials, login removal, restart and control loss independently. |
| Storage | The proxy workload checks SQLite data version on the same observer connection across live traffic and teardown. Reopening requires one account and two logins. Keep only durable account and policy state. No wait, temporary candidate, packet association or UDP grant can resume after restart. |
| Application | Check [shared socket dispatch](../../crates/shaman-quic/src/packet/shared.rs), [authenticated probes](../../crates/shaman-quic/src/packet/shared/probes.rs) and [traversal](../../crates/shaman-quic/src/packet/traversal.rs). Confirm both path validations precede promotion and disabling the listener withdraws direct admission. |

Repeat [Phase 3 §9](phase-3-websocket.md#9-native-signer-physical-checks) for each native custody strategy. Gate one signer, cancel queued accepts, interrupt each tunnel and verify unrelated streams, acknowledgments and timers continue. Measure signer wait, signature time and relay verification separately. Native signer observations are open.

[Freeze #505](https://github.com/jake-tucker/shaman/issues/505) owns stable negotiation and fixtures. The evidence here describes only the unstable contract. [Independent review #1165](https://github.com/jake-tucker/shaman/issues/1165) should reproduce the vectors, address validation, replay and recovery checks separately and record findings independently. Neither decision has been made.

## 10. Pending physical evidence and installed-build checklist (#1210)

1. Use consenting machines, isolated accounts and installed builds on macOS, Windows, Linux and iPhones. Check all desktop CI targets, native discovery, Mac scratch server, affected simulator lifecycle, drafts, permissions and multiple windows. Keep experimental channels isolated.
2. Follow [operator setup](../relay/README.md#optional-udp). Start HTTPS-only with public trust, TLS 1.3, the required hybrid group and full fingerprint forwarding to the owning account shard. Check upgrades, timeouts, buffers, saturation and local-only status. Enable both UDP settings together and route the advertised UDP port separately to that shard, preserving the source. Test different internal and external ports, firewall, container, proxy, DNS, IPv4 and IPv6. A partial configuration or bind failure must stop startup.
3. Upgrade endpoints and relays in either order on the same exact control wire. Test one old leg, disjoint formats, lost return packets, changed mappings, listener failure, stale keys and concurrent control cuts. To retire UDP, withdraw the format, remove both UDP settings and restart in a planned window. Recheck framed and byte joins, direct connectivity, accounts, grants, removals and pair-back. If a check fails, stop and repair forward without resetting trust or restoring stale records.
4. Repeat each principal handoff at least 20 times per physical desktop and phone role. Verify stream, connection, publisher and ordered event markers. Record losses, repeats, control times and useful output separately. Check that a punched route survives relay loss and discovery changes. With no survivor require one replacement publisher, a fresh visible snapshot and no replay of uncertain actions.
5. Report offline time separately. Investigate p95 of 500 ms or more on backup and leg fallback, 1 s or more returning direct and 3 s or more restoring a connection, visible snapshot or LAN discovery. Require 100 consecutive ordinary automated passes before general availability.
6. Pair hour-long settled iPhone runs with and without standby on Wi-Fi and cellular. Measure wakeups, energy and bytes per connection. Targets are at most 5% additional energy, 100 KiB/h additional traffic and zero standby traffic in background or Low Data Mode. Publish anonymous aggregates and missed budgets only.

## 11. Failures, limitations and maintainer decision

Formatting and locked all-target Clippy passed. The focused application, strategy and control suites passed 56/56 with the Linux lab run separately. The seeded delivery and relay UDP unit selection passed 11/11. The public-safety scan covered the reports, templates, fixtures and baselines in CI.

The initial broad Windows sweep passed 2,252/2,259. Repeated each failure by exact name on the same nextest executable and on the prior build of `6fff967b3`. The numbers below count passes. Keep the failures open even where a repeat passed.

| Scenario | Candidate repeats | Unchanged repeats |
| --- | ---: | ---: |
| Broker action after pairing removal | 0/3 | 0/3 |
| Broker remote protocol guidance | 0/3 | 0/3 |
| CLI staged update handoff | 0/1 | 0/1 |
| Reordered status and sole suspect survivor | 11/20 | 14/20 |
| Newer server withholding capabilities | 1/3 | 2/3 |
| Session and tree protocol gap | 2/3 | 3/3 |
| Window-specific notice | 1/3 | 2/3 |

The same-connection timeout, intermittent direct setup, netem timeout, silent-leg latency and full-load carrier retirement require follow-up. Physical validation, independent review, freeze and release approval remain open.
