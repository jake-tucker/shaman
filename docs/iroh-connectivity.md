# What Shaman can learn from iroh

Reviewed 21 December 2026 against [iroh 395220b](https://github.com/n0-computer/iroh/tree/395220b7901c9457534049d3f16dc75652155199) and Shaman `8c8815dd1`. The comparison uses source and earlier Shaman validation. Local results at the end measure changes within Shaman. There is no head-to-head benchmark.

**Shaman can use iroh’s approach to network changes with its existing QUIC transport.** Both systems can start on a relay and move live traffic onto a direct path. When a phone leaves Wi-Fi, the missing piece was telling QUIC which paths might still work. Shaman now checks the old source address and asks surviving paths for fresh proof. In the [simulated handoff](#local-results-from-the-handoff-change), the p95 time to live output fell from 443 ms to 52 ms.

[Connection details](#local-results-for-relay-diagnostics) can now explain why traffic stayed on the relay. We kept the [path selector](#local-results-for-path-choice) and [router settings](#local-results-for-router-mapping) unchanged. [Silent one-way loss](#local-results-for-silent-loss) remains the main delay measured here. It can happen without a network change. Once the relay replies, [a stalled sender can now probe the existing path](#how-shaman-handles-a-framed-fallback).

## Follow one connection

Imagine a phone opening a session on a paired laptop, first at home and then on mobile data.

| Step | Shaman today | Lesson from iroh |
| --- | --- | --- |
| Find the laptop | The phone can use [saved and refreshed addresses](adr/0119-refresh-direct-ways-over-the-pairing.md), a [rotating LAN announcement recognisable by enrolled peers](adr/0120-rediscover-paired-servers-on-the-lan.md), or a relay. The [pinned identity](adr/0115-pin-and-prove-the-whole-identity.md) survives an address change. | Keep address sources replaceable. The [N0 preset](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/endpoint/presets.rs#L80-L126) adds signed publishing and lookup. Public discovery would change who can learn about Shaman machines. |
| Open the session | [Direct QUIC normally gets 100 ms ahead of TCP](../crates/shaman-pairing/src/direct_quic.rs#L32-L43). [Reconnects share a race and backoff](../crates/shaman-pairing/src/reconnect.rs). The [preference order](adr/0121-carry-pairings-over-http3-with-automatic-fallback.md) is direct HTTP/3, direct HTTP/2, relayed QUIC, then HTTP/2 over a WebSocket join, with a local WSL preference where applicable. | Measure time to first usable response separately from time to direct. A relay win can be a successful start. |
| Leave Wi-Fi | [The phone distinguishes lost connectivity, restored connectivity, route changes and constraint changes](../crates/shaman-thin-client/src/lan_discovery.rs#L369-L436). [Shaman invalidates stale evidence](../crates/shaman-pairing/src/redeemer.rs#L1031-L1105). An eligible [active viewer](adr/0123-keep-a-session-usable-across-network-changes-on-ios.md) can have a validated relay backup. | Tell QUIC which local addresses disappeared once a usable route exists. Test whether this saves a timeout. |
| Try direct again | [Authenticated reflection on shared UDP sockets](../crates/shaman-quic/src/packet/automatic.rs) supplies IPv4 and IPv6 candidates. [Peer probes](../crates/shaman-quic/src/packet/shared/probes.rs) and [QUIC validation](../crates/shaman-quic/src/multipath/client.rs) precede use. [Retries depend on the failure and network generation](../crates/shaman-quic/src/packet/traversal.rs#L193-L340). | Learn whether a network is likely to support a direct path from observations already made across connections. Keep trying when evidence changes. |

Three operations can look identical in the UI. [One relay leg can switch from UDP to framed WebSocket](../crates/shaman-relay-protocol/unstable-3.md#L200-L224) while QUIC still uses the relay. QUIC can also move from relay to direct while keeping HTTP/3 streams. Moving from a byte join to QUIC requires a new connection. Only the last operation requires the application to restore subscriptions. [Shaman’s recovery rules](adr/0121-carry-pairings-over-http3-with-automatic-fallback.md) keep one publisher and forbid replaying an uncertain action.

## How iroh moves a live connection off the relay

**One dial creates a QUIC connection with several possible paths.** A relay can carry application traffic while the endpoints look for a direct UDP path. Switching paths preserves the connection and its streams. The [connection API](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/endpoint/connection.rs#L1187-L1234) exposes open paths and changes to the selected path. This snapshot of [iroh](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/Cargo.toml#L1-L4) uses [noq and noq-proto 1.7.0](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/Cargo.lock#L3162-L3187).

1. **Find the peer.** [`Endpoint::connect`](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/endpoint.rs#L1104-L1137) takes the peer’s public key and an application protocol (ALPN). The caller can supply IP addresses or a relay URL. Without a known address, [lookup must find one](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket.rs#L1308-L1320). The [N0 preset](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/endpoint/presets.rs#L102-L126) uses HTTPS and, outside browsers, DNS. Its [signed records publish only relay addresses by default](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/address_lookup/pkarr.rs#L1-L25). This explains why a first dial by key often starts on the relay.

2. **Start one handshake.** iroh [dials one mapped destination in noq](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/endpoint.rs#L1205-L1229). Without a selected path, it sends the same QUIC Initial to [known direct and relay addresses](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/remote_map/remote_state.rs#L799-L845). A [test for concurrent sends](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/remote_map/remote_state.rs#L1574-L1618) verifies that a blocked relay queue cannot delay the direct attempt. TLS 1.3 [checks the expected Ed25519 key](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/tls/verifier.rs#L17-L74). The [application decides which authenticated peers to admit](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/lib.rs#L81-L94).

3. **Keep the relay usable.** The endpoint [chooses a home relay by recent latency](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/net_report.rs#L763-L817) and [maintains its connection](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/transports/relay/actor.rs#L1-L23). The relay [authenticates WebSocket clients](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh-relay/src/protos/handshake.rs#L1-L23) and [forwards encrypted datagrams](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/lib.rs#L97-L103) by endpoint ID. It [drops packets for absent or overloaded recipients](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh-relay/src/server/clients.rs#L199-L235).

4. **Probe direct paths.** Native endpoints gather [local interfaces, configured addresses and router mappings](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket.rs#L1829-L1900) and learn their external address through [QUIC address discovery](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/net_report.rs#L825-L856). Both peers must [negotiate multipath and n0’s NAT traversal extension](https://github.com/n0-computer/noq/blob/192aa482b8f4cdbf39f97b757cebb6b4a787f023/noq-proto/src/connection/mod.rs#L6775-L6808). The QUIC server [advertises candidates](https://github.com/n0-computer/noq/blob/192aa482b8f4cdbf39f97b757cebb6b4a787f023/noq-proto/src/n0_nat_traversal.rs#L198-L223). The client [sends its candidates in `REACH_OUT` and probes the server](https://github.com/n0-computer/noq/blob/192aa482b8f4cdbf39f97b757cebb6b4a787f023/noq-proto/src/n0_nat_traversal.rs#L437-L505), prompting [probes in return](https://github.com/n0-computer/noq/blob/192aa482b8f4cdbf39f97b757cebb6b4a787f023/noq-proto/src/n0_nat_traversal.rs#L783-L821). Each side sends [QUIC `PATH_CHALLENGE` probes](https://github.com/n0-computer/noq/blob/192aa482b8f4cdbf39f97b757cebb6b4a787f023/noq-proto/src/connection/mod.rs#L2151-L2204). A [matching `PATH_RESPONSE`](https://github.com/n0-computer/noq/blob/192aa482b8f4cdbf39f97b757cebb6b4a787f023/noq-proto/src/n0_nat_traversal.rs#L610-L648) lets the client [open the new path as a backup](https://github.com/n0-computer/noq/blob/192aa482b8f4cdbf39f97b757cebb6b4a787f023/noq-proto/src/connection/mod.rs#L5756-L5772).

5. **Select and recover.** The [default selector](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/biased_rtt_path_selector.rs#L79-L106) prefers direct IP over a relay even when relay latency is lower. IPv6 gets a 3 ms advantage over IPv4. Switching within a tier requires a 5 ms improvement after that adjustment. The [per-peer actor](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/remote_map/remote_state.rs#L648-L740) applies the choice across connections, keeping relay paths open as backups. It [reselects on path loss](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/remote_map/remote_state.rs#L589-L631) and [pings paths on network changes, retrying hole punching on major changes](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/remote_map/remote_state.rs#L454-L473).

## Where the designs diverge

iroh races addresses inside a single QUIC handshake. Shaman races ways to reach the application, including transports that cannot share a QUIC handshake. The [queue pressure test](../crates/shaman-served-tests/tests/h3_pairing_application/packet_replacement.rs) reserves every transmit slot on a live relay leg and waits for a rejected QUIC packet. An authenticated direct connection on that same endpoint completed in all 20 runs while the queue remained full.

The two projects also put traversal at different layers. iroh uses noq’s extension. Shaman exchanges candidates inside an [enrolled pairing](adr/0122-forward-quic-packets-and-help-peers-open-a-direct-path.md), where listener state, proxy rules, network generation and the lifetime of each offer are already available. Before moving that exchange down into QUIC, we would need to show that those checks still apply to every outgoing probe and that closing the listener cuts existing punched paths. I would keep the current exchange unless that work delivers a measured improvement.

## Experiments in priority order

### 1. Give QUIC a precise network-change signal

[iroh’s network handler](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket.rs#L1665-L1765) distinguishes major and minor changes. Major changes trigger rebinding, checking the relay and resetting DNS on native platforms. If the interface comes up before the default route, iroh coalesces events and waits to notify QUIC. Its hint treats relay addresses as recoverable and checks whether a direct path’s local IP still exists.

Shaman already had network generations and a multipath coordinator. The original implementation did not call [noq’s endpoint hook](../patches/noq/src/endpoint.rs#L300-L322) in Shaman application code. **Calling it with no hint is risky.** [The pinned implementation](../patches/noq-proto/src/connection/mod.rs#L6738-L6750) defaults to replacing client multipath paths and attempting in-place recovery on the server. A replacement path ID can invalidate the coordinator’s understanding of who owns a path.

Use the [multipath test harness](../crates/shaman-quic/tests/multipath_coordination.rs) to compare current behaviour with one notification per affected endpoint after a usable route returns. Invalidate stale evidence immediately. Delay only the recovery attempt that needs a route. Check direct source availability and relay association ownership separately. Keep permission checks authoritative even if the socket still works.

- Remove Wi-Fi while Ethernet survives, then repeat with a gap before cellular gets a route. Include an unchanged IP after wake and a VPN route change.
- Exercise a punched path with a relay backup. Revoke access during the gap. Verify that a late notification cannot reopen the revoked route or leave an untracked path.
- Compare p95 time from route availability to first live output, connection replacements and duplicate subscriptions. Adopt only if recovery improves without extra churn or lost ownership. Test LAN-only operation separately so waiting for an internet gateway never blocks local work.

### 2. Explain why a connection stays relayed

[iroh’s network report](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/net_report/report.rs#L14-L38) separates UDP reachability by family, observed mapping variation across destinations and relay latency. [It also uses recent history to avoid changing home relay for a small gain](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/net_report.rs#L748-L821). Shaman’s [UDP suppression](../crates/shaman-pairing/src/direct_quic.rs#L474-L520) already remembers a particular network generation, server and destination. This leaves room for a small summary shared across remotes.

Start with local diagnostics only. Combine existing observations by network generation, source socket, interface and family. Record whether reflection succeeded, full-size packets got through, the peer answered and QUIC validated. Compare reflected mappings only for the same source and distinct approved destinations. One reflector means **unknown**. A different mapping suggests why punching may fail but cannot prove a peer is unreachable. Never reuse a candidate across attempts or contact a new public service to fill a missing field.

An example explanation would be “Using relay. IPv6 reached the relay, but the other machine didn’t answer direct probes.” Keep addresses out of the summary. Test against [the NAT lab](../scripts/phase-4-nat.py) with one and two reflectors, destination-dependent mapping, blocked UDP and an IPv6-only success. Only use the result to pace retries after measuring fewer wasted probes without a lower direct success rate.

### 3. Compare equally eligible paths using fresh measurements

[iroh’s selector](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/socket/biased_rtt_path_selector.rs#L18-L85) separates primary and backup paths, gives IPv6 a 3 ms advantage and requires a 5 ms improvement to switch within a tier. This is separate from choosing a home relay. [Shaman’s client survivor selection](../crates/shaman-quic/src/multipath/client.rs#L2447-L2472) prioritises confirmed probes, outstanding acknowledgements and route preference, then path ID. [The server coordinates with peer status](../crates/shaman-quic/src/multipath/server.rs#L960-L1065).

First count how often two healthy direct paths actually coexist. If rare, skip this work. Otherwise log a hypothetical choice using fresh RTT before the path-ID tie-break. Test jitter, sustained IPv6 degradation and abrupt loss. Compare switches per minute and p95 interactive response time. Keep a dead path ineligible immediately. Avoid opening extra paths just to measure them or letting each end independently choose a different winner.

## A separate baseline for silent loss

A phone can keep its IP and receive data while outbound UDP disappears. No interface event is required. Experiment 1 cannot be expected to fix this. The [Phase 4 fixture](validation/phase-4-udp-traversal.md#L145-L163) measured p95 of **1,025 ms to output** and **1,051 ms to control** under silent outbound loss, against a [provisional 500 ms investigation threshold](validation/phase-4-udp-traversal.md#L223). These are historical figures. Later changes including `754690aee` added [bounded recovery and explicit return-path coordination](../crates/shaman-relay-protocol/unstable-3.md#L206-L224).

Repeat the [one-way loss and quiet receiver cases](../crates/shaman-served-tests/tests/h3_pairing_application/packet_udp.rs) on current code before tuning timers. Separate time to detect the miss, time to change each leg and time to deliver the next application update. Vary the cut relative to the 500 ms check interval. Report idle check traffic too. [iroh’s path event stream](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/endpoint/connection.rs#L1200-L1232) is a useful model for correlating transitions with measurements.

## What to leave alone

- **Identity and relay admission.** Shaman pins a [whole identity with hardware and hybrid signing options](adr/0115-pin-and-prove-the-whole-identity.md). A [relay login grants no pairing trust](adr/0046-admit-to-a-relay-by-login-and-form-trust-by-invite-alone.md). Sharing [noq ancestry](quic-dependency-patches.md) makes transport ideas transferable. Replacing the endpoint would still require preserving these contracts and the HTTP/2 fallback.
- **Router configuration.** iroh [enables port mapping in its default feature set](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/Cargo.toml#L150-L151). [UPnP, PCP and NAT-PMP](https://github.com/n0-computer/iroh/blob/395220b7901c9457534049d3f16dc75652155199/iroh/src/portmapper.rs#L10-L33) can improve reachability but change router state and can trigger prompts. Consider opt-in mapping only if measurements show a meaningful population that could benefit. Preserve [explicit external UDP configuration](adr/0121-carry-pairings-over-http3-with-automatic-fallback.md).
- **Wire formats.** All three initial experiments can run locally using existing observations. None requires changing the pairing or relay wire.

## Local results from the handoff change

On macOS arm64, the [live HTTP/3 fixture](../crates/shaman-quic/tests/multipath_coordination.rs) cut the punched path, held relay replies until a new probe left the client and then let the relay answer. Both runs used a 400 ms silence threshold and the same loopback router. The control used the previous `mark_path_doubtful` call. The second run supplied a local address set without the old source. Timing starts at notification and includes the hold and polling. Output measures reading through a newly generated revision after both ends select the relay. The test checks sequence, HTTP/3 stream ID, TLS exporter and QUIC path IDs.

| 20 runs per case, nearest-rank p95 | Both schedulers on relay | Live output |
| --- | ---: | ---: |
| Previous notification | 427 ms | 443 ms |
| Missing local source and fresh relay proof | 27 ms | 52 ms |

The coordinator now clears evidence when the network changes, even while paused. A [connection-scoped notification](../patches/noq/src/connection.rs#L1040-L1049) lets [the coordinator](../crates/shaman-quic/src/multipath/client.rs#L1486-L1530) revalidate paths in place on resume. It avoids notifying other connections on a shared endpoint. It consumes the latest change once a route returns. Another 50 runs with a gap before recovery gave 27 ms to switch and 52 ms to output at p95. There were no replacement connections or duplicate subscriptions. The tests check a second direct path without a gateway, coalesced changes, an unchanged source, a delayed switch back and relay or peer revocation during the gap. The phone fixture also exercises a same-address wake and a foreground VPN notification. These are simulated events. They do not measure OS notification delay, cellular radio behaviour, a physical VPN change or new connection setup.

A standby waits for spare path capacity before joining or spending a single-use recovery credential. A primary can use the reserve. During a handoff with no primary, a relay can use the reserve if it is the sole surviving route. In Low Data Mode, Shaman releases a speculative relay when a permitted direct path survives. If a relay is already replacing the primary, retirement of its old path leaves the replacement alive even when a failed direct path stays open for a later switch back. Both ends must validate the replacement before it can carry work. The [phone fixture](../crates/shaman-quic/tests/common/packet_viewing.rs) exercises these rules in seven cases.

A live socket can hide a failed return path. The previous scheduler sometimes sent the backup’s validation reply over the primary, leaving the client waiting for confirmation. The [noq patch](quic-dependency-patches.md) sends that reply on the backup first. A retry can still use the primary if the reply is lost. [Per-path counters](../crates/shaman-quic/tests/multipath_coordination.rs) verify that the backup carries no application data during the check.

Run `cargo nextest run --locked --test multipath_coordination --test h3_pairing_application --stress-count 20 --success-output immediate -E 'test(source_loss_switches) | test(network_change_preserves) | test(lan_only_handoff) | test(changing_network_cancels) | test(phone_viewing_batches)'`.

## Local results for relay diagnostics

Connection details now distinguish a relay check that got no reply, a short or full-size reply, an unanswered direct probe, an authenticated answer and a QUIC-validated path. The last direct result belongs to the selected peer. Relay observations are shared locally within a network generation. Both expire after 60 seconds. The snapshot contains no addresses, and the note shared with peers omits these observations.

The [Linux namespace fixture](validation/phase-4-udp-traversal.md#4-reproducible-commands-placeholders) sent full-size checks from one socket to two lab destinations. With only one reply the comparison stayed unknown. The second reply showed the same mapping under independent translation and a different mapping under destination-dependent translation. Blocking outgoing UDP produced two unanswered checks. The comparison expires after five seconds and requires the same local socket, address, interface when known, and address family. Separate HTTP/3 tests cover IPv6-only success and refreshing a relay leg. These diagnostics add no discovery traffic and do not change retry timing.

## Local results for path choice

**Keep the current selector.** I counted simultaneous direct routes on each change of primary or validated backups in the [client coordinator](../crates/shaman-quic/src/multipath/client.rs). The first pass required both ends to have validated the route, permission, fresh standby proof and no outstanding suspicion. The second pass counted the direct primary even while waiting for an ACK, plus every ready direct backup. Both passes treated configured and punched direct paths as direct, even though they have different priorities.

| HTTP/3 cases on macOS arm64 | Runs per pass | Two healthy direct paths | Two direct paths including a primary awaiting an ACK |
| --- | ---: | ---: | ---: |
| Stream handoff, relay start and retry, phone wake, IPv6 punch | 80 | 0 | 0 |
| Relay UDP retirement and listener withdrawal | 40 | 0 | 0 |
| Positive control with Wi-Fi and Ethernet deliberately opened together | 20 | 18 | 20 |

The counts use 20 runs per fixture. A run counts once if the pair ever appeared. The second pass saw both paths in every positive control. The first pass can miss the brief interval before the fixture cuts Wi-Fi. The Linux namespace run also showed at most one healthy direct path during each of its 12 scenarios. These controlled workloads cannot establish rates on user networks. They give no reason to open more paths, bias IPv6 or add a second decision maker. Revisit the switch rate and interactive latency experiment if a workload regularly has two ready paths of the same priority.

## Local results for silent loss

The [ordinary regression](../crates/shaman-served-tests/tests/h3_pairing_application/packet_udp.rs) uses a shortened 260 ms interval. Twenty runs on the unchanged `18b60dfd5` build measured p95 of 26 ms to output and 920 ms to control during active one-way loss. That timing cannot be compared directly with the production interval below.

The [manual profile](../crates/shaman-served-tests/tests/h3_pairing_application/packet_loss.rs) uses 500 ms checks, a 2 s size recheck and two UDP legs on one authenticated HTTP/3 connection. It cuts one direction without a network notification. For each row, the table gives nearest-rank p95 milliseconds **from the cut** across 20 runs at each of four offsets on macOS arm64. The first loss column measures the first dropped check. Local switch records when the affected leg stops sending over UDP. Confirmation records when the relay acknowledges the request to send replies over WebSocket.

| Loss, 80 samples each | First lost check | Detected | Local switch | Relay confirmed | Live output | Control |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Caller to relay | 502 | 1,005 | 1,005 | 1,005 | 24 | 1,885 |
| Server to relay | 501 | 1,004 | 1,004 | 1,004 | 1,887 | 1,888 |
| Full-size returns to quiet caller | 2,010 | 2,513 | 2,513 | 2,514 | 2,608 | Idle |

Active cases issue a grant update and a health request at the cut, 0, 125, 250 or 375 ms after a reply. In all 80 caller cuts the update arrived before local fallback. A healthy return direction can hide stalled requests. Under server loss both requests and output stalled.

Quiet cuts follow a full-size reply by 0, 625, 1,250 or 1,875 ms. Small updates initially passed through in all 80 trials, giving a misleading 32 ms p95. For the table the caller stays idle until a full-size check drops. The server then queues an 8 KiB prompt through its loopback API. In all 80 trials the receiver dropped full-size data before detection and received the final marker on its original event stream after confirmation. From **issuing the update** to that marker the p95 was **621 ms**. The rest of the cut-to-output time includes deliberately waiting for the first lost check.

Each idle sample covered eight check exchanges on one verified leg, averaging 4.02 seconds. It sent 16 UDP datagrams including four full-sized ones, totalling 5,792 payload bytes in each direction. This excludes IP and UDP headers, WebSocket traffic and radio costs. It measures the leg alone.

**Investigate detection and retransmission separately.** From first lost check to detection the p95 was about 504 ms. Switching local sends took at most 10 microseconds at p95 across the cases. The relay acknowledged the queued preference within 1.1 ms at p95 on loopback. Under server loss the p95 from confirmation to live output was another 883 ms. The [500 ms investigation threshold](validation/phase-4-udp-traversal.md#10-pending-physical-evidence-and-installed-build-checklist-1210) remains open. Shortening a periodic timer would also increase idle traffic. Production intervals are unchanged.

Run `cargo nextest run --locked --test h3_pairing_application --run-ignored only --success-output immediate -j 1 --stress-count 20 -E 'test(measure_silent_udp_loss) | test(measure_quiet_udp_loss)'`.

### Can QUIC recover sooner when a relay switches to WebSocket?

**Yes, when the sender has outstanding stream data.** In one trace without a concurrent health request, five QUIC probe timeouts had expired by the time the relay replied, 1,004 ms after the cut. QUIC waited another 723 ms for the next probe. The peer acknowledged a newer packet, [loss detection](https://www.rfc-editor.org/rfc/rfc9002.html#section-6.1) requeued the missing stream bytes and the update arrived less than 3 ms after the probe. In separate runs, a ping from the sender cut the wait after the relay reply to 1 ms. A ping from the receiver left an 820 ms wait.

An isolated build of `136360c40` on macOS arm64 tried four actions at the [relay reply](../crates/shaman-relay-protocol/unstable-3.md#L217-L224). That reply acknowledges the request for framed returns. Older relays can echo the request without acting on it. Only the peer can acknowledge a QUIC packet. All runs used one QUIC path on loopback. They do not measure other paths sharing the connection, internet latency or mobile networks.

Each trial kept [one authenticated HTTP/3 connection](../crates/shaman-served-tests/tests/h3_pairing_application/packet_udp.rs#L589-L721) open. The active cases used the manual profile’s requests and offsets, rotating the order of the methods. The two extra cases cut server sends at 0 and 250 ms, ten trials per offset, without a concurrent health request. The last case discarded the first outgoing QUIC datagram after the relay reply, before the WebSocket queue. Each cell gives nearest-rank p95 **milliseconds from the relay reply**, calculated from individual waits.

| Loss and outcome | Trials per action | No signal | [Path ping](../patches/noq/src/path.rs#L323-L327) | [Network change](../patches/noq-proto/src/connection/mod.rs#L6696-L6838) | Guarded probe |
| --- | ---: | ---: | ---: | ---: | ---: |
| Server to relay, live update | 80 | 825 | 8 | 6 | 11 |
| Caller to relay, health response | 80 | 817 | 7 | 9 | 11 |
| Server to relay, final marker after a 24 KiB prompt | 20 | 823 | 803 | 41 | 48 |
| Server to relay, live update with one extra drop | 20 | 823 | 856 | 58 | 56 |

The prototype checked that the sending path was validated and available, with unacknowledged stream data on an established connection. It intervened only if QUIC had backed off, no time-based loss decision was pending and more than one ordinary probe interval remained. It requested a path ping and, where supported, an immediate ACK. It brought one timeout forward to one interval from the signal, using the path’s round-trip time, variation and ACK delay before backoff. It kept the backoff count and allowed no second intervention until a new ACK.

The guard acted in 152 of the 160 active trials. The table includes all 160. It skipped all eight idle trials and all 16 quiet-receiver trials with the guard enabled. In the latter, the missing data was at the other end.

**When to signal.** The comparison waited for the relay reply so a relay supporting framed returns could redirect the peer’s ACK first. A missed check alone cannot tell which direction failed. A separate 64-trial test sent one ping either at the local switch or after the reply. From the local switch, median time to live output was 1.11 versus 1.31 ms respectively. For health responses it was 1.48 versus 1.71 ms. There were 16 runs per timing and direction. The relay replied in just 0.37 ms at the median. Waiting can cost a relay round trip on a real link.

**Keep the signal local to the sending path.** A plain ping can [wait behind a full congestion window](../patches/noq-proto/src/connection/mod.rs#L2447-L2487). A lost ping can postpone the next probe. The network-change call marked all paths recoverable, cleared local addresses across the connection, reset backoff and could rotate connection IDs. One trace showed six immediate ACK requests before the peer replied. Switching one relay leg needs none of those address changes.

**The earlier deadline can fire too soon.** A separate test held each outgoing WebSocket datagram on the server leg until 80 ms after enqueue. It added no delay to relay control or the other direction. Each action got eight trials with a small update and no health request. The guard intervened seven times. In all seven, the old path’s timing estimate caused a timeout and two extra immediate ACK requests before the first ping left the queue. In all eight plain ping trials, the peer answered before the next timeout.

The experiment used a test-only relay reply hook. It left production code and timers unchanged.

**From the cut**, the guarded probe reduced p95 to live output from 1,808 to 1,012 ms and to a health response from 1,751 to 1,011 ms in the active cases. Detection alone still took about a second at p95 on loopback.

### How Shaman handles a framed fallback

When a verified UDP check goes unanswered, the sender switches to WebSocket and requests framed returns. The [matching relay reply](../crates/shaman-pairing/src/relay/packet/udp.rs#L684-L739) can now wake the sending connection. A relay can only acknowledge the request. The peer still has to acknowledge a QUIC packet before QUIC can use that evidence to recover missing stream data.

The notification expires when the recheck ends, UDP recovers, the UDP grant changes or expires, or the port is withdrawn. The scheduler checks the active path and route permission. The [packet adapter](../crates/shaman-quic/src/packet.rs#L86-L118) checks the live relay association and generation, releases the route table and matches the path’s remote address. A full scheduler queue drops the notification. Paused clients and clients waiting for a new network also skip it.

[QUIC can send one ping](../patches/noq-proto/src/connection/mod.rs#L3324-L3380) with an immediate ACK request where supported. The validated sender must have an outstanding stream frame, spare congestion credit and more than one ordinary probe interval left on a backed-off timer. A pending time-based loss decision takes priority. The ping follows [congestion control](https://www.rfc-editor.org/rfc/rfc9002.html#section-7) and pacing. Losing it leaves the existing [probe timeout](https://www.rfc-editor.org/rfc/rfc9002.html#section-6.2.1) in place. Fresh application writes still start their usual wait. Repeated replies cannot trigger more pings in the same stall.

A full congestion window or another lost packet can still leave the sender waiting for the ordinary timeout. A quiet receiver cannot probe on the sender’s behalf. The UDP check intervals are unchanged.

### Measured recovery with the sender probe

On macOS arm64, the sender probe cut about 800 ms from p95 recovery during active one-way UDP loss. **Detection still took about one second at p95**, above the 500 ms investigation threshold.

The [manual profile](../crates/shaman-served-tests/tests/h3_pairing_application/packet_loss.rs) compared `a768ae655` with the implementation in `9f2591052`. The two debug builds ran in pairs with alternating launch order. Each used a single QUIC path, a loopback relay and one authenticated HTTP/3 subscription. Each row covers 80 trials per build, 20 at each of the four offsets above. The times are nearest-rank p95 milliseconds. Each wait from the relay reply was measured within its own trial.

| Loss and outcome | From cut before | From cut with probe | From relay reply before | From relay reply with probe |
| --- | ---: | ---: | ---: | ---: |
| Server to relay, live update | 1,814 | 1,006 | 826 | 3 |
| Caller to relay, health response | 1,791 | 1,006 | 840 | 8 |
| Full-size returns to quiet caller, final marker | 2,609 | 2,616 | 145 | 166 |

After the relay replied, 132 of 160 active trials waited over 100 ms before the change. None did with the probe. The quiet receiver showed no improvement. That case measures from the cut, including the wait for the first dropped full-size check before issuing the update.

In all 20 idle samples per build, eight check exchanges sent 16 UDP datagrams and 5,792 payload bytes per leg. These measurements cover loopback. They do not establish latency or battery cost on cellular networks, across the internet or with a second QUIC path carrying traffic.

### When the sender still has to wait

A separate instrumented copy of `1ad06607d` switched the notification on and off in the same binary. Each trial cut server sends 0 or 250 ms after a UDP reply, with no concurrent health request. There were ten runs per offset and setting. Times are nearest-rank p95 milliseconds **from the relay reply** to live output on the original subscription. The two small-update cases use a grant change. The larger one waits for the end of a 24 KiB prompt.

| Extra condition on the server leg | Signal off | Signal on | Probes queued when enabled |
| --- | ---: | ---: | ---: |
| Hold each outgoing WebSocket datagram for 80 ms | 1,065 | 186 | 18 of 20 |
| Drop the first outgoing datagram after confirmation | 903 | 907 | 18 of 20 |
| Send the 24 KiB prompt | 991 | 887 | 0 of 20 |

With queue delay, the peer received one ping and one immediate ACK request in each of the 18 trials that queued a probe. Losing the first datagram could still leave recovery to the original timer. The large-update timings varied even though the sender skipped every probe. Ten further large-update runs showed why. At confirmation, QUIC had 20,432 or 22,832 bytes in flight against a 12,000-byte congestion window. The extra ping needs spare credit.

In ten further trials both legs lost outgoing UDP together. The server had outstanding stream data and queued one probe each time. The caller also received the notification but had no bytes in flight and never queued a probe.

## Local results for router mapping

The [namespace lab](validation/phase-4-udp-traversal.md#4-reproducible-commands-placeholders) put the serving listener behind a simulated IPv4 gateway. The standalone datagrams and the authenticated HTTP/3 stream test agreed in all four cases. The session continued over the relay whenever the direct path failed.

| Gateway behaviour | Result |
| --- | --- |
| Different source port per destination and restricted inbound traffic | Relay |
| Same translation with inbound forwarding to the listener | Relay |
| Inbound forwarding and a stable source port matching reflection | Direct |
| Stable port with traffic blocked in one direction | Relay |

All four trials start with the same destination-dependent translation and restricted inbound traffic. Before sending authenticated traffic, the lab verifies the origin of a datagram at each end. For inbound-only forwarding the listener received the peer's packet from port 6002. Its reply came from port 7001 instead of the reflected port 6001. The last trial verifies both directions with a stable mapping before blocking one.

The gateway rules model the effect of a lease on new flows. They do not exercise a gateway discovery protocol or estimate how many routers provide that behaviour. Opening the inbound port allowed a test datagram from a third party through even when it did nothing for Shaman. This is a reason to keep mapping off by default and protect explicit external UDP configuration. No host router was queried or changed.
