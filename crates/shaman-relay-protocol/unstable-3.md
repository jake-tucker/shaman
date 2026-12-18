# Staged relay control contract

[Issue #1193](https://github.com/jake-tucker/shaman/issues/1193) implements
the codec and the two observers of one WebSocket in `v3`. The root still
speaks only `unstable-2`. The coordinated switch belongs to #1200.

## Framing and proof

Use `Frame::decode` and `Frame::encode` for one JSON text message of at most
65,536 UTF-8 bytes. Limit WebSocket messages before allocating. Unknown
fields are extensions. Reject unknown commands, malformed fields and invalid
transitions without executing them. Unknown reasons still refuse or close.
Never log control frames. All opaque tokens are unpadded URL-safe base64.
Pins are exactly 64 lowercase hex digits.

Each socket starts independently at `/connect`. The transport authenticates
the configured relay with Web PKI, TLS 1.3 and X25519MLKEM768, including
through proxies. Only loopback may use HTTP. Forward the full
`Shaman-Server-Fingerprint` header intact. It routes the request only.

1. Endpoint → relay `hello` offers only `unstable-3`, the full tagged
   identity in `key` and a Boolean `packets` (absent means false).
   Choose the protocol before interpreting the key. Both generations read
   the other's greeting and `refused` with `version_not_supported`, the
   relay's supported list and the side behind. Never retry a lower protocol.
2. Relay → endpoint `challenge` follows canonical identity validation and
   equality of the entire header pin with the recomputed pin. Generate a
   fresh 32-byte OS nonce per socket. The endpoint independently checks
   the exact protocol, nonce length and configured canonical address.
3. Endpoint → relay `proof` signs ASCII `shaman-relay identity proof` and
   one NUL followed by four fields, each prefixed by its byte length as a
   big-endian u32. In order they are ASCII `unstable-3`, canonical relay
   address in UTF-8, raw nonce and the complete canonical Hello identity.
   Use the identity's implied scheme and signature bounds, including both
   components for hybrid. Use the inbound signing context for accepts.
4. Relay → endpoint `proven` follows successful verification on that socket
   and the standing lookup. Its optional login is a label. Confirm packets
   only when both offered and enabled. Each endpoint and the relay must
   negotiate separately on every wait, join, accept and recovery socket.

## After proof

Both sides apply `Control::server` to endpoint messages and `Control::relay`
to relay messages, in order before acting or sending. Abandon the socket
on failed writes. A fresh socket has taken no request since proof.
Only the account shard may admit a join. It must check both current logins,
account, target, serving policy, limits and ownership at request, acceptance
and replacement. Hold capacity and log space before notifying a wait.
Never infer authority from a pin, account label, handle or route.

| Endpoint → relay | Relay → endpoint | Result |
| --- | --- | --- |
| `begin_login` | `login_started`, then `login_done` | May make another request |
| `list_logins` | `logins` | Keep valid entries, tolerate unreadable entries and `cut_short` |
| `forget` | `forgotten` | Cut access and close |
| `wait` | `waiting`, then zero or more `reach` | Dedicated byte wait |
| `join` by pin or `accept` by 32-byte name | `joined` | Binary byte stream only |
| `packet_wait` | `packet_waiting`, then zero or more `packet_reach` | Separate dedicated wait, serving machines only |
| `packet_join` by pin | `packet_joined` | Caller leg |
| `packet_accept` by 32-byte name on a fresh socket | `packet_joined` | Serving leg |
| `packet_recover` on a fresh socket | `packet_recovered` | Replace one lost owner |

A phone never registers a wait. `reach` on the caller's relay observer
requires the target's acknowledged packet wait and produces a random
single-use handle. The shard routes it to that wait and expires it with
the pending request. `accept` consumes the pending request and matching
fresh proven target together. Send its two replies to caller and serving
socket respectively. The wait stays independent. `packet_refused` ends a
packet request. Use `refused` for general failures, including login and
cap reasons. Missing packet support permits a separate byte join with fresh
pairing proof. Never reinterpret a packet as a byte stream.

## One joined leg

The proven socket identifies the owner for every control below. Binary
messages carry one complete opaque inner datagram of 1–1,200 bytes, with
no destination field. WebSocket remains available throughout negotiation.
Neither a join nor a control reply establishes end-to-end validation.

* Either side → other `ping` carries a u64 id. Only the other side may
  answer `pong` with that id. Allow one outstanding ping per direction.
  Coalesce idle keepalives at 15 seconds independently of recovery.
* Endpoint → relay `offer`, then relay → endpoint `select`. Each sends a
  list of at most 16 distinct u8 format ids. Select the first relay id
  also offered by the endpoint or null for no match. Unknown ids cannot
  match a local enabled list. Phase three sends only empty lists.
* Relay → endpoint `credentials` only on HTTPS after selection. The grant
  contains the selected format, public relay host (IP literal or ASCII DNS
  name up to 253 bytes), nonzero u16 port, 11-byte collision-checked route,
  independent fresh 32-byte keys in each named direction, absolute expiry
  in Unix seconds and serial. Serial and expiry are nonzero u64. Serial
  starts at one per socket and advances by one per issue, even across
  format changes. Endpoint → relay `rekey` requests rotation of the current
  serial once. The relay may also rotate proactively. Retire previous keys
  before counter reset, expiry, exhaustion or usage limits.
* Bind each grant to protocol, relay, account, both identities, association,
  leg, ownership generation, format, purpose, direction, serial and expiry.
  The format implementation must check expiry and validate the return
  address and payload size before use. Either side → other `withdraw`
  immediately invalidates the selected format, routes, keys and queued
  sends on this leg. Reject stale control and datagrams. Require fresh
  negotiation and validation for any replacement. Preserve the other leg.
* Endpoint → relay `packet_release` stops data immediately. Relay →
  endpoint `packet_closed` ends the association on release or unilateral
  cut. Drop both owners, reservations and credentials. No recovery grace
  after explicit cuts, revocation, shutdown or restart.

## Unexpected socket loss

Each joined result carries a shared random 32-byte association id, leg,
nonzero u64 generation (initially one) and an independent random 32-byte
single-use credential. Keep these in memory only. On unexpected loss
the shard calls `lost` with the monotonic loss instant plus 15 seconds.
Fence old sends, drop keys and buffered traffic, retain capacity and try
alternatives immediately. Expire the reservation even if no request arrives.

The endpoint echoes that leg's recovery tuple on a newly proven socket.
Under the shard's ownership lock, recheck standing and the stable account,
then call `replace` with the current instant. Require completion strictly
before the deadline. Match relay, proven identity and the entire tuple.
The old owner is consumed before the new reply. Rotate the credential,
increment generation without wrapping and start on WebSocket. Revalidate
changed addresses and the end-to-end path. Never replay work.

The shard, timers, transport security, pump and UDP validation are caller
responsibilities in #1194–1196, #1200 and #1203. This module opens no
sockets and grants no pairing access.

## Synthetic vectors

`tests/fixtures/server.jsonl` and `relay.jsonl` pin directional text frames,
including both cross-cutover refusals. `proofs.jsonl` alternates Hello and
captured Proof for the four deterministic test identities in
`IdentityKind::ALL` order, seed 32 copies of 0x11. Use the challenge in
`relay.jsonl` (32 copies of 0x42). Signatures may be randomized. Verify the
captured bytes instead of expecting a fresh signature to be identical.

## Local checks for #1193

macOS arm64, Rust 1.99.1, base `67f92a7b6`. Host Cargo commands used
`SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"`. These results cover
the staged contract and the existing live wire. They do not establish
cross-platform interoperability or release approval.

* `cargo fmt --check` and `cargo clippy --locked --all-targets -- -D warnings` passed.
* `cargo nextest run --locked --test relay_control` passed all 13 integration tests.
* `cargo nextest run --locked --tests --stress-count 100 -E 'binary(=relay_control) | (package(=shaman-relay-protocol) & test(/^v3::/))'`
  passed 100 consecutive rounds of all 15 scenarios (1,500 passes).
  Round duration in seconds, nearest rank from nextest output, was
  0.850 median, 1.653 p95, 1.793 p99 and 2.098 worst. These are test
  execution times, unrelated to handoff latency.
* `cargo nextest run --locked --tests` stopped on the existing serving
  route count (28 session read routes, expected 23). Repeating that test
  on the same build reproduced it. With `--no-fail-fast`, 12,212 passed,
  15 failed and 35 were skipped. All staged scenarios passed.
* Rerunning those 15 with `--no-fail-fast -E <failing-tests>` gave the
  same ten failures here and on the unchanged base. These cover the
  route count, listener capacity, peer activity, two relay offers, four
  remote session cases and proxy log redaction. Of the other five, one
  relay GitHub test and four thin-client compatibility tests passed on
  immediate rerun. Repeating that group with `--stress-count 5` yielded
  22/25 passes here and 24/25 on base. The intermittent failures in those
  repeats were thin-client compatibility tests. The workspace is not green.
* `scripts/build-ios-core.sh` and the iOS 27.2 simulator build passed.
  `scripts/ios-pair-scratch-server.sh --test` paired and read the initial
  session, then failed at the second prompt assertion in
  `LivePairingTests.swift:75` on three attempts. Two used disabled provider
  executables and one supplied a local Codex fixture. The last scratch
  database held only the initial prompt and its failed turn. This limits
  the evidence to the earlier pairing and reading steps. No live provider
  was required for the staged protocol checks.
