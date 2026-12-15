# Can one HTTP/3 subscription survive losing Wi-Fi?

**Yes on loopback, provided the endpoints retain the connection and can use a validated path.** All ten live runs carried the original stream from LAN to relay to punched direct and back. Losing the LAN and the relay socket together exposed a separate limit. A fresh relay proof succeeded while QUIC had no path ID left. With a fourth ID available the same stream recovered. When recovery failed, a fresh HTTP/2 byte join restored the view from a snapshot.

**Recommendation for the maintainer** — keep end-to-end HTTP/3, both fallback transports and the independent relay legs. Reserve replacement credit, require two-sided path selection, and add strict amplification accounting to the blockers alongside TLS startup, signing isolation and cancellation. This lab gives no release approval.

[Prototype a live HTTP/3 stream across direct, UDP and WebSocket relay paths](https://github.com/jake-tucker/shaman/issues/1166) · [first run](traces/run-01.txt) · [all traces](traces/) · [interactive replay](replay.html)

## Reproduce

This directory is a disposable nested workspace on the throwaway branch `prototype/live-h3`. Do not merge. Open the downloaded **replay.html** locally for the first run, or run the lab from a checkout of the branch with Python 3, the repository Rust toolchain and its native build prerequisites.

```sh
cd crates/shaman-pairing/prototype-live-h3
python3 run.py
```

Use `python3 run.py live recover pressure spare` for a shorter tour. Run `python3 summary.py` to check the saved traces. After building, `python3 repeat.py` replaces those traces with ten new rounds. The replay stays pinned to the original capture. The runner downloads locked sources through Cargo, edits local copies under `.lab` and builds offline into `target`. Deleting those two directories removes the generated code and builds. No production dependency, schema, relay or pairing changes.

The [runner](run.py) borrows the Initial cipher workaround, handshake instrumentation and reserved transport parameter from [the first QUIC lab](https://github.com/jake-tucker/shaman/blob/f2de443d878dfff9ceafc79ea9faef736c55e2f0/crates/shaman-pairing/prototype-quic/REPORT.md). It adapts h3-quinn 0.0.12 to noq 1.7.0 and h3 0.0.9. All experiments need the unsupported rustls 0.23.49 change. The two dependency deprecation warnings are expected. The packet-number-space fix and fallible startup remain outstanding.

## What happened

Ten rounds of 15 scenarios on one arm64 Mac, macOS 27.2.1, Rust 1.99.1. Each scenario starts a fresh process. Connection A means the original QUIC connection in that process. The endpoints compare TLS exporters in memory at each checkpoint and check fresh pinned proofs, roles, ALPN and negotiated facts. No exporter, packet, credential, address or identity is logged. Stream 0 checks pairing health. Stream 4 carries newline-delimited revision numbers. The reader checks every increment, including after a pause. Connection B uses a new handshake, health and an HTTP/2 subscription on stream 3.

| Scenario | Result across ten runs |
| --- | --- |
| `live` | A/4 throughout, including mixed legs and both WebSockets. No missing, repeated or reordered revisions. Median worst read gap 17.57 ms, largest 19.13 ms. |
| `cold`, `loss`, `retry`, `proxy` | Three separate 1,200-byte opening datagrams. Dropping the third before the second leg, requiring Retry, or starting with both UDP legs blocked still produced a working subscription. |
| `recover` | Kill LAN and the client relay socket. Change the outer UDP port, prove a new WebSocket, rotate keys, reject stale ownership and validate a new QUIC path. A/4 survived. Median worst read gap 130.72 ms, largest 139.59 ms. |
| `pressure` versus `spare` | Lose all three routes together. With three IDs, every fourth open returned `MaxPathIdReached`. With four IDs, A/4 recovered every time. Largest observed read gap with spare credit 143.52 ms. |
| `boundary`, `expire`, `pressure` | Fence A, wait for producer exit, then prove B. Fresh join through snapshot and next revision took 9.39–20.01 ms, excluding interruption and detection. One uncertain POST took effect once. No replay. |
| `revoke` | Login loss removed the relay while punched direct continued. Blocking direct routes and closing on peer removal stopped the publisher. No recovery through the withdrawn route. |
| `stall` | A second handshake held a signer for 100 ms. A health request on the first connection took 105.11–114.92 ms from signer entry. Admission shed excess work at 64 and returned all slots. Progress during the hold failed. |
| `baseline` versus the borrowed read | The minimal adapter returned code zero for a cancelled pending read in all ten runs. Borrowing the stream for one poll let the peer see `H3_REQUEST_CANCELLED`. The sibling continued and subsequent health succeeded. |
| `two` versus `strict` | After two 1,200-byte Initials the normal scheduler sent 7,248 bytes every time. Reserving a full segment stopped it at 6,048 until more credit arrived. Both completed. |

The 15-second association clock is **injected** at 14,999, 15,000 and 15,001 ms. The first permits recovery. Equality and later release the join. Real QUIC timers continue running during a short interruption with a 25 ms unanswered-action check. This does not show a connection surviving a real 15-second blackout. The interval between reads includes time spent driving the scenario and buffering. The producer sleeps 12 ms between writes. These are descriptive samples, not phone or release latency estimates.

### Inspect a handoff

In [run one](traces/run-01.txt), follow `BEGIN live`. The server's STREAM frame counters increase first on path 0, then 1, then 2, back on 1 and finally 0. These count all streams on a path and disappear when its stats retire. The relay retains both controls. Each leg switches independently. Zero means framed WebSocket, 1 and 2 are separate UDP format IDs with the same lab layout. Test withdrawal by either party, disjoint and unknown formats, a 1,231-byte ceiling on one direction, blocked uplink and downlink, and reactivation only after fresh agreement and bidirectional checks. Later the listener closes, leaving the relay. Restoring LAN and withdrawing the login preserves direct work.

[Legs](src/leg.rs) use one format/type byte, an 11-byte random route, four sequence bytes and a 16-byte ChaCha20-Poly1305 tag. A 1,200-byte payload produces 1,232 bytes. Directional keys and routing state change on negotiation. A padded challenge, reply and returned cookie validate the outer socket. Corrupt, duplicate and stale envelopes are rejected. The high-water counter discards reordered packets too. A production replay window must tolerate reordering. Each WebSocket binary message carries one complete inner datagram. The TCP proxy forwards bytes only.

[Routes](src/routes.rs) map four loopback aliases to the same two noq endpoints. The relay decrypts each leg separately and sees opaque QUIC data. The reflected outer sockets also carry simultaneous authenticated probes and punched QUIC traffic. [The driver](src/main.rs) waits for the client's open and the server's established event. It changes scheduling at both ends. The original LAN path stays allocated in the return experiment. The replacement-network experiment validates a fresh alias instead. The former shows return on a restored tuple only.

### Costs and bounds

Read final counters as inner packets and bytes in LAN, relay, punched and recovered order. Each outer leg reports UDP datagrams, UDP payload bytes, WebSocket messages and calculated framed bytes in both directions combined. The first cold run moved 26,809 inner bytes in 80 packets, or 29,369 UDP bytes per leg. The proxy run moved 24,477 inner bytes in 81 messages, 24,833 and 24,853 framed bytes respectively. The first expired case used 16,144 bytes of inner TLS traffic for the [fresh byte join](src/byte.rs) through the next revision. Different lifetimes and payloads preclude a throughput comparison. Counts exclude proof and control traffic, probes, outer network headers and retransmission below the measured layer.

The lab admits one association, including while standing by or recovering. A second reservation fails. Explicit cuts invalidate the leg immediately. Cases end with zero joins. One shared queue holds 32 packets plus an in-flight operation. The largest sampled occupancy was 15. The pump discards work older than 500 ms before forwarding. Byte pipes hold 16 KiB per side. The [signing control](src/stall.rs) holds 63 synthetic admission slots and one real handshake. It exercises an intentionally synchronous callback, not the full hardware queue. The first lab covers the shared worker separately.

## Changes to carry into the phased spec

1. **Reserve one usable replacement beyond active, standby and in-progress paths.** Check peer connection IDs too. Replenish credit while a path still works. On exhaustion with no survivor, start a fresh authenticated alternative promptly. A relay credential cannot restore path credit. Never trade away a surviving validated path just to regain credit.
2. **Check both ends before promotion.** Give each relay generation a distinct authorised route, fence late completions and update both schedulers. A path in backup status can remain unused behind a silently dead primary. Require a real coordination and failure detection experiment. Preserve one publisher at the client, including when the previous server cannot acknowledge cancellation.
3. **Enforce the full pre-validation byte budget.** In the two-datagram control with a 5 ms stagger, 7,248 exceeds 3 × 2,400 by 48 bytes. The trace reports 96 bytes above noq's more conservative internal counter because it recorded 2,384 received bytes. The scheduler allows a full segment if even one byte remains. Require checks including buffered datagrams, coalescing and retransmissions. The conservative lab guard needs deadlock and loss coverage. Keep the three-datagram target and permit extra exchanges. Never count encapsulation. The first attempt at Retry assumed the next incoming was validated and failed twice. Two unvalidated arrivals preceded the validated one in each recorded run. Validate each arrival before admitting costly work under Retry.
4. **Fix cancellation and signing before shipping.** Keep the receive handle accessible during pending reads. Test unfinished uploads, credit reclamation, ACKs, timeouts and cancellation on a blocked signer. Moving accept to a blocking worker alone left the endpoint stalled. Preserve the existing signature and admission budgets.

## What this lab cannot establish

- Both endpoints, control decisions and relay run in one process over IPv4 loopback. The harness coordinates path changes, accounts, one login pair, recovery time, policy and candidate exchange. It uses real fresh `unstable-2` transcript signatures and full fingerprint checks over a lab WebSocket exchange, with a fixed logical loopback relay address. It does not implement the future wire, a real account service, production grants, enrollment, shard routing, web PKI or a deployed reverse proxy. The single-use credential is checked under the shared lock. Race, restart, expiry during proof, resource pressure, malicious traffic and queued sends during revocation still require integrated checks.
- The machine uses software fixtures for a hybrid client and software ML-DSA-87 server. The observed inner suite was AES-256-GCM with TLS 1.3 and X25519MLKEM768. Verify all identity combinations, both suites and native custody independently. No live identities were used.
- Relay hops serialize send and receive. The lab injects MTU ceilings and loss, uses local route gates and shares the probe context in memory. It does not exercise NAT filtering, real radio switches, interface binding, mobile suspend, energy, app size, signing hardware, independent control progress under load or production stream backpressure. Run [the verification matrix](https://github.com/jake-tucker/shaman/issues/1164#issuecomment-7737400110) on Linux, Windows, macOS and iPhone. The relay freeze and independent review remain separate.
