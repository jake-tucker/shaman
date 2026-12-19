# Relay control contract

The relay, servers and phones speak only `unstable-3` ([#1200](https://github.com/jake-tucker/shaman/issues/1200)).
The byte-only projection omits the optional packet offer and uses the same proof.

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
to relay messages, in order before acting or sending. Act only on
`Disposition::Apply`. Discard `Disposition::Ignore` without replying,
installing keys or changing the carrier. Abandon the socket on failed
writes. A fresh socket has taken no request since proof.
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
cap reasons. A `login_needed` refusal of an idle request leaves the
socket ready for `begin_login`. Missing packet support permits a separate
byte join with fresh pairing proof. Never reinterpret a packet as a byte
stream.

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
  sends on this leg. If both sides withdraw at once, each ignores the
  other's withdrawal. Until the next selection, the endpoint counts
  serials of grants already in flight without installing their keys.
  The relay ignores an in-flight rekey request for keys it already
  rotated or withdrew. Reject duplicate requests, serial gaps and stale
  datagrams. Require fresh negotiation and validation for any replacement.
  Preserve the other leg.
* Endpoint → relay `packet_release` stops data immediately. Relay →
  endpoint `packet_closed` ends the association on release or unilateral
  cut. While awaiting closure, the endpoint ignores in-flight pings,
  pongs, selections, withdrawals and grants. Drop both owners,
  reservations and credentials. No recovery grace after explicit cuts,
  revocation, shutdown or restart.

## Optional UDP format 1 (#1203)

Phase 3 and TCP-only relays select no format. A Phase 4 relay needs both
[UDP settings](../../docs/relay/configuration.md) and HTTPS. Each participating
joined socket uses `Control::stage_udp` before negotiation. See the
[interoperability checks](../../docs/validation/phase-4-udp-traversal.md).
The relay calls `UdpRoutes::issue` under the account shard lock after
rechecking standing. This performs the relay's credentials transition.
Write its result once, over the proven HTTPS control. The endpoint applies
the frame through `Control::relay` as usual. A failed write drops the owner.
Keep the socket and its WebSocket data path throughout. No selection or
successful decryption validates a return address or authorizes forwarding.
Require validation and a bidirectional 1,232-byte path check on each leg
before moving data (#1204–1205). No fragmentation or reassembly.

### Data envelope

All integers are big endian. One outer UDP datagram carries one inner
datagram. The 16-byte clear header is the entire AEAD associated data.

| Offset | Bytes | Value |
| --- | --- | --- |
| 0 | 1 | 0x10 (format 1 in the high nibble, data type 0 in the low nibble) |
| 1 | 11 | opaque route |
| 12 | 4 | unsigned sequence, starting at 1 |
| 16 | 1–1,200 | encrypted inner datagram |
| final 16 | 16 | full ChaCha20-Poly1305 tag |

Reserve 0x10–0x1f for this format, disjoint from QUIC with fixed bit set
and from long headers. Keep fixed-bit greasing off on shared sockets.
Types 0x11-0x18 carry return-path and size checks. Drop invalid input without trying another parser.
Draw 88 random bits from the OS on every issue. Reserve by atomic insert in
one shared table for the listener across shards, failing after eight
collisions. The hint identifies only a candidate account, association, leg
and generation. Check the live owner, route and tag on that shard. Retire
the mapping with the grant. A restarted listener starts empty.

### Return-path checks (#1204)

Use the same configured socket, grant, directional keys, monotonically
spent sequence and replay window as data. The authenticated first byte
separates the purposes. Never feed echo bytes to QUIC or count them as
inner amplification credit. Each echo is exactly 72 bytes including the
usual header and tag. Its 40 encrypted bytes start with the endpoint's
fresh random 16-byte request ID. Require zero padding after these fields.

| Type | Sender | Following the ID |
| --- | --- | --- |
| 0x11 | Endpoint | Nothing |
| 0x12 | Relay | Fresh random 16-byte challenge |
| 0x13 | Endpoint | Same challenge |
| 0x14 | Relay | Family byte (4 or 6), u16 port, 4 or 16 address bytes in network order |

Keep one exchange per grant for less than five seconds from its start
on each side. The endpoint pins the resolved relay tuple and local socket
generation. The shard checks the current account, association, leg and
owner generation. Reply once, only to the packet source. Only a proof
matching the challenge, ID and exact source tuple replaces the validated
return path. Seal that tuple only to its owner. A failed rebind leaves
the old path unchanged. Retirement discards both paths. Keep observations
in memory for this attempt alone. Require a separate size check before
moving data. The listener budgets 4,096 arrivals per second and
each grant permits eight authenticated echo inputs per second at the relay.

On the shared endpoint socket, split each coalesced receive by stride,
including a short last datagram. Dispatch fixed-bit-set datagrams to QUIC,
reserve 0x20 for peer probes and drop unknown types. A relay-only binding
admits neither direct QUIC nor probes. Use a concrete permitted local
address and interface and recheck route and proxy policy on each use.

### Full-sized checks and forwarding (#1205)

Use 0x15, 0x16, 0x17 and 0x18 respectively for the same request,
challenge, proof and observation with the body padded with zeros to
1,200 bytes. Require exactly 1,232 bytes at every step. The type is
authenticated. A short challenge, proof or observation cannot complete
a full-sized attempt. Share the single attempt slot, sequence space,
rate budget and replay window with the short exchange. The relay learns
that the full challenge arrived only from the matching proof at the
same tuple. The endpoint waits for the matching full observation.
Neither counts these packets or any envelope bytes as QUIC input.

Expire size evidence at five seconds. A short exchange cannot renew it.
Discard it on a changed validated tuple, network, owner or grant. Keep
using WebSocket during initial checks. Try up to three full checks per
approved destination, including alternate local sources, on each new
grant. Without a previously working destination, withdraw on exhaustion.

On a working leg, check reachability every 500 ms and repeat the full
check every two seconds. After one missed round trip, send over WebSocket
and stop offering the old reflection. Give the same binding four seconds
for full checks at the start of the round and one and three seconds in.
Then try the other approved family from the grant, if available. If both
fail, return to the previously working destination. While viewing on this
relay or carrying application traffic, wait four seconds between rounds.
Otherwise withdraw the grant and stop checking. New work or a viewer can
wake the same leg with a fresh offer. Recheck policy and require a new
full observation on every grant, including rotation at the same address.

A joined endpoint can request framed replies with ping ID
`0x5348414d414e0001` and allow validated UDP again with
`0x5348414d414e0002`. These ordered hints apply to that leg alone. Data
arrival order does not override them. Neither hint establishes a path.
An older relay simply echoes the ID and its usual size expiry still
applies. Coalesce changes while a ping is outstanding. Use a separate
ordered ping and pong to confirm explicit withdrawal. Replacement requires
a new offer and fresh keys.

A relay reader submits only whole inner datagrams to the association.
Check live ownership, standing, listener namespace and destination leg
independently. Write UDP immediately under that fence or enqueue one
bounded WebSocket frame. Count only inner bytes on successful writes.
The local status distinguishes open WebSockets from the last data
carrier observed on each leg. Neither describes end-to-end readiness.
Changing a carrier leaves the QUIC route and connection untouched.

### Directional derivation

Concatenate the fields below without padding. Text is UTF-8 followed by
one zero byte. Pins and tokens are raw bytes. For each direction form C
in this order.

1. Text `unstable-3`, canonical relay address as text, this leg's 32-byte
   endpoint pin and 32-byte association.
2. Leg byte (caller 0, serving 1), u64 ownership generation, format byte
   1, purpose byte 0x10, direction byte (to relay 0, to endpoint 1).
3. U64 serial, u64 expiry in Unix seconds, grant host as text, u16 port,
   11-byte route.

For each direction draw an independent fresh 32-byte OS secret. Use it
as the HMAC-SHA-256 key over text `shaman udp grant`, stable signed i64
account id, full 32-byte caller pin, full 32-byte serving pin and C.
Send only the resulting 32-byte seed in the corresponding credentials
field. This binds relay-private admission facts without exposing them to
the endpoint or using a mutable login label. On both sides use that seed
as the HMAC-SHA-256 key over text `shaman udp data` and C. Use the full
digest as the RFC 8439 ChaCha20-Poly1305 key.

### Limits and retirement

Nonce = eight zero bytes followed by the four sequence bytes. Spend the
sequence before writing, even on failure. Never reset under the same key.
Serialize sends, opens and control changes per owner. An authenticated
sequence advances a 128-bit sliding bitmap. Accept each sequence at most
once, at most 127 behind the highest. A failed tag cannot move the window.

Each grant lasts 600 seconds. Poll `udp_rekey_due` on the control timer
and after each packet. Rotate proactively on the relay or request the
current serial once on the endpoint at 60 seconds remaining, at sequence
2^24 − 1,024 in either direction, or after 2,048 failed tag checks.
These are conservative per-grant budgets. At expiry (inclusive), after
sequence 2^24 or after 4,096 failed verifications, retire both directions
even if rotation has stalled. Malformed headers, route misses and known
replays never reach the cipher. Keep only WebSocket until fresh credentials
and validation. Withdrawal also requires a new offer and selection.

Only queue bounded plaintext work tied to the current grant. Check the
grant again at the synchronous socket write. Withdrawal, rotation, loss,
release and cuts invalidate queued work and reception together. A delayed
grant crossing a withdrawal consumes only its serial.

### Synthetic known answers

`tests/fixtures/udp.txt` contains lowercase hex seed and complete datagram
separated by a space, first to relay then to endpoint. Generated independently
with Node crypto HMAC and chacha20-poly1305. Inputs are relay
`https://relay.example`, account 7, caller leg, pins filled with 0x01
(caller) and 0x08 (serving), association filled with 0x02, generation 3,
serial 4, expiry 2100000000, host `udp.example`, port 443, route filled
with 0x05, OS secret filled with 0x06 upstream or 0x07 downstream,
sequence 1 and five plaintext bytes `hello`.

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

In the pairing adapter, pass the closed leg to `PacketDialer::recover`.
It starts the connection owner's alternatives before dialing. The owner can
cancel recovery when another way wins. The new upgrade verifies the same
relay afresh. It starts on WebSocket. The validation callback must
check the new path with the existing QUIC connection before publishing it.
Failed validation releases the candidate. The shard retains the original
capacity and log reservation until the first outstanding deadline expires
or either side explicitly cuts the association.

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
